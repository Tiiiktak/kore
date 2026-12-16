// Per-window terminal engine (REX-33 .. REX-41):
// - HiDPI WebGL2 with automatic software fallback + backdrop-blur disable on context loss
// - Binary WS stream (PROTOCOL_VERSION = 3) with since_seq zero-flicker resume (term.reset ONLY on TERM_SEQ_GAP)
// - 64-bit BigInt APC nonce verification
// - WS pipelined input queue that NEVER drops buffered keystrokes + optional canonical predictive echo
// - Waiting Cover state + 15s SSE->WS auto-recovery (no permanent SSE lock-in)
// - Hidden-pane >15s auto-unsub + 0-RTT local reflow decoupled from remote Owner PTY resize
// - @xterm/addon-search, @xterm/addon-web-links, OSC 133 prompt jump, OSC 52 permission gate, Shift-hold mouse bypass
// - Client-side 0-RTT Vim Copy Mode, Selection Copy Sheen, 41 themes + WCAG contrast + Force Theme Palette
// - Deduplicated mouse-motion & focus reporting (eliminates dropped TUI clicks)
import { Terminal } from '@xterm/xterm'
import { FitAddon } from '@xterm/addon-fit'
import { WebglAddon } from '@xterm/addon-webgl'
import { Unicode11Addon } from '@xterm/addon-unicode11'
import { SearchAddon, type ISearchOptions } from '@xterm/addon-search'
import { WebLinksAddon } from '@xterm/addon-web-links'
import { kPost, TOKEN } from '@/lib/api'
import { copyText } from '@/lib/clipboard'
import { markActed } from '@/lib/seen'
import { withBase } from '@/lib/base'
import { getResolvedTheme, subscribeTheme } from '@/lib/theme'
import { kws } from './kws'
import {
  FTYPE_TERM_APC_EVENT,
  FTYPE_TERM_DATA,
  FTYPE_TERM_RESUME_ACK,
  FTYPE_TERM_SEQ_GAP,
  FTYPE_TERM_SNAPSHOT,
  SNAPSHOT_MODE_ALT_SCREEN,
  SNAPSHOT_MODE_CANONICAL_ECHO,
  SNAPSHOT_MODE_MOUSE_ANY,
  decodeApcEvent,
  decodeSnapshot,
  decodeSnapshotSync,
  decodeUtf8Json,
  type ActivityRecord,
  type DecodedBinaryFrame,
  type DecodedSnapshot,
} from './binary-wire'
import {
  copySheenGet,
  cursorRoundedGet,
  cursorThicknessGet,
  fontGet,
  forceThemePaletteGet,
  markWebglContextLost,
  minContrastGet,
  mouseModeGet,
  osc52ReadPolicyGet,
  osc52ReadPolicySet,
  osc52WritePolicyGet,
  osc52WritePolicySet,
  predictiveEchoGet,
  themeIdGet,
  wantsWebgl,
} from './settings'
import { isMacPlatform, keybindingsStore } from '@/lib/keybindings'
import {
  remapAnsiToThemePalette,
  resolveXtermTheme,
  type TerminalThemeMeta,
} from './themes'
import { VimCopyModeController, type CopyModeState } from './copy-mode'

const COLS_MIN = 20
const COLS_MAX = 400
const ROWS_MIN = 5
const ROWS_MAX = 200
const INPUT_BATCH_CODEPOINTS = 4096
const MAX_WS_INFLIGHT = 16
const HIDDEN_PAUSE_MS = 15_000
const SSE_RECOVERY_MS = 15_000
const MAX_PROMPT_MARKS = 500

export interface TermSession {
  node_ip: string
  name: string
  writable: boolean
  window?: number
  pane?: number
}

export interface WaitingState {
  visible: boolean
  mode: 'connecting' | 'reconnecting' | 'offline' | 'degraded' | 'error'
  reason: string
  detail?: string
  canRetry: boolean
}

export interface Osc52Request {
  id: number
  kind: 'read' | 'write'
  preview?: string
  respond: (allow: boolean, remember?: 'allow' | 'deny') => void
}

export interface CursorMetric {
  x: number
  y: number
  width: number
  height: number
  color: string
  visible: boolean
  thickness: number
  rounded: boolean
}

export interface CopySheenRect {
  x: number
  y: number
  width: number
  height: number
  nonce: number
}

export interface CopyBlockOverlay {
  x: number
  y: number
  width: number
  height: number
  cursorX: number | null
  cursorY: number | null
  cellW: number
  cellH: number
}

export interface KoreTerminalOptions {
  onWaitingState?: (state: WaitingState | null) => void
  onQueuedCount?: (chars: number) => void
  onCopyModeChange?: (state: CopyModeState) => void
  onCopyBlockOverlay?: (rect: CopyBlockOverlay | null) => void
  onProgramBgChange?: (bgHex: string | null) => void
  onActivityEvent?: (records: ActivityRecord[]) => void
  onOsc52Prompt?: (req: Osc52Request) => void
  onCursorChange?: (metric: CursorMetric) => void
  onCopySheen?: (rect: CopySheenRect) => void
  onSearchResults?: (results: { resultIndex: number; resultCount: number }) => void
}

export interface KoreTerminal {
  focus(domFocus?: boolean): void
  blur(): void
  fit(): void
  reload(): void
  setVisible(visible: boolean): void
  setFont(px: number): void
  applyRenderer(): void
  applyMouseMode(): void
  applyTheme(): void
  send(data: string): void
  setCtrl(on: boolean): void
  getSelection(): string
  clearSelection(): void
  clearInputQueue(): void
  retryConnection(): void
  searchFindNext(query: string, opts?: ISearchOptions): boolean
  searchFindPrev(query: string, opts?: ISearchOptions): boolean
  searchClear(): void
  jumpPrompt(dir: 'prev' | 'next'): boolean
  toggleCopyMode(): boolean
  exitCopyMode(): void
  triggerCopySelection(): void
  getCursorMetric(): CursorMetric | null
  dispose(): void
}

// Live terminals, so settings changes (font / renderer / mouse / theme / contrast / cursor)
// broadcast live to every mounted terminal pane, and Quick Look (⌘Y) can read xterm selections.
const registry = new Set<KoreTerminal>()
let activeFocusedTerminal: KoreTerminal | null = null

export function getActiveTerminalSelection(): string {
  if (activeFocusedTerminal) {
    const sel = activeFocusedTerminal.getSelection().trim()
    if (sel) return sel
  }
  for (const t of registry) {
    const sel = t.getSelection().trim()
    if (sel) return sel
  }
  return ''
}

if (typeof window !== 'undefined') {
  ;(window as unknown as { __koreGetTermSelection?: () => string }).__koreGetTermSelection =
    getActiveTerminalSelection
}

export function broadcastTerminalSettings() {
  for (const t of registry) {
    t.setFont(fontGet())
    t.applyRenderer()
    t.applyMouseMode()
    t.applyTheme()
  }
}

// Unicode wcwidth helper for safe canonical predictive echo column tracking (CJK / combining chars)
function charDisplayWidth(cp: number): number {
  if (cp <= 0x1f || (cp >= 0x7f && cp <= 0x9f)) return -1
  // Zero-width / combining marks & format controls
  if (
    (cp >= 0x0300 && cp <= 0x036f) ||
    (cp >= 0x1ab0 && cp <= 0x1aff) ||
    (cp >= 0x1dc0 && cp <= 0x1dff) ||
    (cp >= 0x200b && cp <= 0x200f) ||
    (cp >= 0x2028 && cp <= 0x202e) ||
    (cp >= 0x2060 && cp <= 0x206f) ||
    (cp >= 0x20d0 && cp <= 0x20ff) ||
    (cp >= 0xfe00 && cp <= 0xfe0f) ||
    (cp >= 0xfe20 && cp <= 0xfe2f) ||
    cp === 0xfeff ||
    (cp >= 0xe0100 && cp <= 0xe01ef)
  ) {
    return 0
  }
  // East Asian Wide / Fullwidth / CJK / Emoji blocks
  if (
    cp >= 0x1100 &&
    (cp <= 0x115f ||
      cp === 0x2329 ||
      cp === 0x232a ||
      (cp >= 0x2e80 && cp <= 0x303e) ||
      (cp >= 0x3040 && cp <= 0xa4cf) ||
      (cp >= 0xa960 && cp <= 0xa97f) ||
      (cp >= 0xac00 && cp <= 0xd7a3) ||
      (cp >= 0xf900 && cp <= 0xfaff) ||
      (cp >= 0xfe10 && cp <= 0xfe19) ||
      (cp >= 0xfe30 && cp <= 0xfe6f) ||
      (cp >= 0xff00 && cp <= 0xff60) ||
      (cp >= 0xffe0 && cp <= 0xffe6) ||
      (cp >= 0x1f300 && cp <= 0x1fbff) ||
      (cp >= 0x20000 && cp <= 0x3fffd))
  ) {
    return 2
  }
  return 1
}

function measureEchoColumns(data: string): number {
  if (typeof data !== 'string' || !data) return 0
  let cols = 0
  for (const ch of data) {
    const cp = ch.codePointAt(0)
    if (cp === undefined) return 0
    const w = charDisplayWidth(cp)
    // Skip predictive echo for control chars or combining/zero-width clusters
    if (w <= 0) return 0
    cols += w
  }
  return cols
}

// Identify global Kore shortcuts that xterm MUST NOT swallow when focused so they bubble to App.tsx.
function isGlobalKoreShortcut(ev: KeyboardEvent): boolean {
  // If a multi-key Leader sequence (e.g. ctrl+b>h / ctrl+shift+b>v) or exclusive Key Mode
  // (e.g. RESIZE MODE) is active, let the follow-up key bubble cleanly to App.tsx.
  const kb = keybindingsStore.getSnapshot()
  if (kb.pendingSequence.length > 0 || kb.activeMode !== null) {
    return true
  }

  const key = (ev.key || '').toLowerCase()
  const code = ev.code || ''
  const mac = isMacPlatform()
  const mod = mac ? ev.metaKey : ev.ctrlKey || ev.metaKey

  // macOS explicit Ctrl+B leader chord (ctrl+b>...) while preserving Ctrl+K/P/Y/F/D/etc. for shell readline
  if (mac && ev.ctrlKey && !ev.metaKey && !ev.altKey && !ev.shiftKey) {
    if (key === 'b' || code === 'KeyB') return true
    return false
  }

  // Alt+1..9 workspace jump & Alt+W close pane
  if (ev.altKey && !ev.metaKey && !ev.ctrlKey && !ev.shiftKey) {
    if (/^Digit[1-9]$/.test(code) || /^[1-9]$/.test(key)) return true
    if (key === 'w' || code === 'KeyW') return true
    return false
  }

  // Control+Meta+I (macOS ⌃⌘I Path Browser)
  if (mac && ev.ctrlKey && ev.metaKey && !ev.altKey && !ev.shiftKey) {
    if (key === 'i' || code === 'KeyI') return true
    return false
  }

  // Alt + Mod combinations (directional focus, float, minimize, focus history, peek, unread, Linux Path Browser / split down)
  if (ev.altKey && mod && !(mac && ev.ctrlKey)) {
    if (
      ev.key === 'ArrowLeft' ||
      ev.key === 'ArrowRight' ||
      ev.key === 'ArrowUp' ||
      ev.key === 'ArrowDown' ||
      key === 'enter' ||
      code === 'Enter' ||
      key === 'm' ||
      code === 'KeyM' ||
      key === '[' ||
      key === ']' ||
      code === 'BracketLeft' ||
      code === 'BracketRight' ||
      key === 't' ||
      code === 'KeyT' ||
      key === 'u' ||
      code === 'KeyU' ||
      key === 'i' ||
      code === 'KeyI' ||
      (!mac && (key === 'd' || code === 'KeyD'))
    ) {
      return true
    }
    return false
  }

  // Mod + Shift combinations (Copy Mode, Undo Close, Split, Leader chord, Palette, Path Goto, Dock, Zoom, Workspaces)
  if (mod && ev.shiftKey && !ev.altKey && !(mac && ev.ctrlKey)) {
    if (
      key === 'c' ||
      code === 'KeyC' ||
      key === 't' ||
      code === 'KeyT' ||
      key === 'd' ||
      code === 'KeyD' ||
      key === 'b' ||
      code === 'KeyB' ||
      key === 'p' ||
      code === 'KeyP' ||
      key === 'g' ||
      code === 'KeyG' ||
      key === 's' ||
      code === 'KeyS' ||
      key === 'm' ||
      code === 'KeyM' ||
      key === 'enter' ||
      code === 'Enter' ||
      key === '[' ||
      key === ']' ||
      code === 'BracketLeft' ||
      code === 'BracketRight'
    ) {
      return true
    }
    return false
  }

  // Mod (no Shift, no Alt) global Kore shortcuts — Meta+* on macOS (preserving Ctrl+K/P/Y/F// readline), Ctrl+* on Linux/Windows
  if (mod && !ev.shiftKey && !ev.altKey && !(mac && ev.ctrlKey)) {
    if (
      key === 'f' ||
      code === 'KeyF' ||
      key === 'k' ||
      code === 'KeyK' ||
      key === 'p' ||
      code === 'KeyP' ||
      key === '.' ||
      code === 'Period' ||
      key === '`' ||
      code === 'Backquote' ||
      key === 'y' ||
      code === 'KeyY' ||
      key === '/' ||
      code === 'Slash' ||
      key === 'b' ||
      code === 'KeyB'
    ) {
      return true
    }
    // Meta+D (split right on macOS) and Meta+Enter (split auto on macOS);
    // keep bare Ctrl+D passing through to xterm as shell EOF!
    if (ev.metaKey && !ev.ctrlKey) {
      if (key === 'd' || code === 'KeyD' || key === 'enter' || code === 'Enter') {
        return true
      }
    }
  }

  return false
}

interface Frame {
  kind: 'full' | 'rows'
  text?: string
  dirty?: Array<[number, string]>
  scroll?: number
  cols: number
  rows: number
  cx: number
  cy: number
  cvis: boolean
  state?: string
  prime?: boolean
}

interface PendingInput {
  clientSeq: number
  data: string
  inflight: boolean
  sentAt: number
}

const utf8Decoder = new TextDecoder('utf-8', { fatal: false })

function resolveTermBg(resolved: 'light' | 'dark' = getResolvedTheme()): string {
  const fallback = resolved === 'dark' ? '#070708' : '#141418'
  try {
    return getComputedStyle(document.documentElement).getPropertyValue('--term-bg').trim() || fallback
  } catch {
    return fallback
  }
}

function parseOscColorToHex(raw: string): string | null {
  const s = raw.trim()
  if (/^#[0-9a-fA-F]{6}$/.test(s)) return s.toLowerCase()
  const rgbMatch = s.match(/^rgb:([0-9a-fA-F]{2,4})\/([0-9a-fA-F]{2,4})\/([0-9a-fA-F]{2,4})$/i)
  if (rgbMatch) {
    const comp = (hex: string) => hex.slice(0, 2).toLowerCase()
    return `#${comp(rgbMatch[1])}${comp(rgbMatch[2])}${comp(rgbMatch[3])}`
  }
  return null
}

function decodeBase64Utf8(b64: string): string | null {
  try {
    const bin = atob(b64.replace(/\s+/g, ''))
    const u8 = new Uint8Array(bin.length)
    for (let i = 0; i < bin.length; i++) u8[i] = bin.charCodeAt(i) & 0xff
    return utf8Decoder.decode(u8)
  } catch {
    return null
  }
}

function encodeBase64Utf8(text: string): string {
  const bytes = new TextEncoder().encode(text)
  let bin = ''
  const chunk = 0x8000
  for (let i = 0; i < bytes.length; i += chunk) {
    bin += String.fromCharCode(...bytes.subarray(i, i + chunk))
  }
  return btoa(bin)
}

export function createKoreTerminal(
  host: HTMLElement,
  session: TermSession,
  say: (m: string) => void,
  winId: string,
  onCtrl: (on: boolean) => void = () => {},
  onReady: () => void = () => {},
  onSelectionChange: (text: string) => void = () => {},
  opts: KoreTerminalOptions = {},
): KoreTerminal {
  const s = session
  const id =
    winId +
    '|' +
    s.node_ip +
    '/' +
    s.name +
    (s.window != null ? '#' + s.window + (s.pane != null ? '.' + s.pane : '') : '')

  let fit: FitAddon | null = null
  let webgl: WebglAddon | null = null
  let searchAddon: SearchAddon | null = null
  let stream: { kind: 'ws'; id: string } | EventSource | null = null
  let wire: '' | 'bytes' | 'screen' | 'text' = ''
  let far: { cols: number; rows: number } | null = null
  let farSure = false
  let tapFresh = false
  let pendingGapReset = false
  let lastSeq = 0
  let modeBits = SNAPSHOT_MODE_CANONICAL_ECHO
  let got = 0
  let downs = 0
  let errRetries = 0
  let wdog: ReturnType<typeof setTimeout> | 0 = 0
  let retryTimer: ReturnType<typeof setTimeout> | 0 = 0
  let sseRecoveryTimer: ReturnType<typeof setInterval> | 0 = 0
  let hiddenPauseTimer: ReturnType<typeof setTimeout> | 0 = 0
  let httpRetryTimer: ReturnType<typeof setTimeout> | 0 = 0
  let visible = true
  let pausedForHidden = false

  let inputQueue: PendingInput[] = []
  let httpSending = false
  let predictedEchoCols = 0
  let geomAsked = ''
  let geomBusy = false
  let borrowed = false
  let focused = false
  let disposed = false
  let ctrlArmed = false
  let readyFired = false
  let activeThemeMeta: TerminalThemeMeta | null = null
  let osc52ReqCounter = 1
  let sheenCounter = 1

  // REX-38: OSC 133 prompt line marks
  const promptMarks: number[] = []
  // REX-41: Focus & mouse motion deduplication state
  let lastFocusSent: boolean | null = null
  let lastMouseMotionKey = ''
  let shiftHeld = false

  const emitWaiting = (state: WaitingState | null) => {
    try {
      opts.onWaitingState?.(state)
    } catch {
      /* ignore */
    }
  }

  const totalQueuedChars = () => inputQueue.reduce((acc, item) => acc + item.data.length, 0)
  const emitQueued = () => {
    try {
      opts.onQueuedCount?.(totalQueuedChars())
    } catch {
      /* ignore */
    }
  }

  const markReady = () => {
    if (readyFired) return
    readyFired = true
    emitWaiting(null)
    try {
      onReady()
    } catch {
      /* ignore */
    }
  }

  function computeTheme() {
    const resolvedMode = getResolvedTheme()
    const { meta, xtermTheme } = resolveXtermTheme(themeIdGet(), {
      resolvedMode,
      minContrast: minContrastGet(),
      termBgOverride: resolveTermBg(resolvedMode),
    })
    activeThemeMeta = meta
    return xtermTheme
  }

  const term = new Terminal({
    allowProposedApi: true,
    convertEol: true,
    cursorBlink: false,
    cursorStyle: 'block',
    cursorInactiveStyle: 'outline',
    disableStdin: true,
    scrollback: 10000,
    fontSize: fontGet(),
    fontFamily: '"JetBrains Mono", Monaco, Menlo, "Cascadia Mono", Consolas, "DejaVu Sans Mono", monospace',
    fontWeight: 400,
    fontWeightBold: 600,
    macOptionClickForcesSelection: true,
    theme: computeTheme(),
  })

  const unsubTheme = subscribeTheme(() => {
    if (disposed) return
    term.options.theme = computeTheme()
    emitCursorMetric()
  })

  const selDisp = term.onSelectionChange(() => {
    if (disposed) return
    try {
      onSelectionChange(term.getSelection() || '')
    } catch {
      /* ignore */
    }
  })

  function computeCursorMetric(): CursorMetric | null {
    if (disposed) return null
    const screen = host.querySelector('.xterm-screen') as HTMLElement | null
    if (!screen || term.cols <= 0 || term.rows <= 0) return null
    const hostRect = host.getBoundingClientRect()
    const screenRect = screen.getBoundingClientRect()
    if (screenRect.width <= 0 || screenRect.height <= 0) return null
    const cellW = screenRect.width / term.cols
    const cellH = screenRect.height / term.rows
    const buf = term.buffer.active
    const relY = buf.baseY + buf.cursorY - buf.viewportY
    const inViewport = relY >= 0 && relY < term.rows
    const x = screenRect.left - hostRect.left + buf.cursorX * cellW
    const y = screenRect.top - hostRect.top + relY * cellH
    const color =
      (typeof term.options.theme?.cursor === 'string' && term.options.theme.cursor) || '#ffcb6b'
    return {
      x,
      y,
      width: cellW,
      height: cellH,
      color,
      visible: inViewport && focused && !copyMode.isActive(),
      thickness: cursorThicknessGet(),
      rounded: cursorRoundedGet(),
    }
  }

  let cursorEmitScheduled = false
  function emitCursorMetric() {
    if (disposed || !opts.onCursorChange || cursorEmitScheduled) return
    cursorEmitScheduled = true
    requestAnimationFrame(() => {
      cursorEmitScheduled = false
      if (disposed) return
      const m = computeCursorMetric()
      if (m) opts.onCursorChange?.(m)
    })
  }

  function computeCopyBlockOverlay(): CopyBlockOverlay | null {
    if (disposed || !copyMode.isActive()) return null
    const range = copyMode.getBlockRange()
    if (!range) return null
    const screen = host.querySelector('.xterm-screen') as HTMLElement | null
    if (!screen || term.cols <= 0 || term.rows <= 0) return null
    const hostRect = host.getBoundingClientRect()
    const screenRect = screen.getBoundingClientRect()
    if (screenRect.width <= 0 || screenRect.height <= 0) return null
    const cellW = screenRect.width / term.cols
    const cellH = screenRect.height / term.rows
    const buf = term.buffer.active
    const visTop = Math.max(range.topRow, buf.viewportY)
    const visBot = Math.min(range.botRow, buf.viewportY + term.rows - 1)
    if (visTop > visBot) return null
    const offsetX = screenRect.left - hostRect.left
    const offsetY = screenRect.top - hostRect.top
    const st = copyMode.getState()
    const curRelY = st.cursor.row - buf.viewportY
    const curVisible = curRelY >= 0 && curRelY < term.rows
    return {
      x: offsetX + range.leftCol * cellW,
      y: offsetY + (visTop - buf.viewportY) * cellH,
      width: (range.rightCol - range.leftCol + 1) * cellW,
      height: (visBot - visTop + 1) * cellH,
      cursorX: curVisible ? offsetX + st.cursor.col * cellW : null,
      cursorY: curVisible ? offsetY + curRelY * cellH : null,
      cellW,
      cellH,
    }
  }

  let blockOverlayScheduled = false
  function emitCopyBlockOverlay() {
    if (disposed || !opts.onCopyBlockOverlay) return
    if (!copyMode.isActive() || !copyMode.getBlockRange()) {
      opts.onCopyBlockOverlay(null)
      return
    }
    if (blockOverlayScheduled) return
    blockOverlayScheduled = true
    requestAnimationFrame(() => {
      blockOverlayScheduled = false
      if (disposed) return
      opts.onCopyBlockOverlay?.(computeCopyBlockOverlay())
    })
  }

  function fireCopySheen(overrideRect?: { x: number; y: number; width: number; height: number } | null) {
    if (!copySheenGet() || !opts.onCopySheen) return
    if (overrideRect && overrideRect.width > 0 && overrideRect.height > 0) {
      opts.onCopySheen({
        x: overrideRect.x,
        y: overrideRect.y,
        width: overrideRect.width,
        height: overrideRect.height,
        nonce: sheenCounter++,
      })
      return
    }
    const selEl = host.querySelector('.xterm-selection') as HTMLElement | null
    const hostRect = host.getBoundingClientRect()
    let rect: CopySheenRect
    if (selEl) {
      const boxes = selEl.querySelectorAll('div')
      if (boxes.length > 0) {
        let minX = Infinity
        let minY = Infinity
        let maxX = -Infinity
        let maxY = -Infinity
        for (const b of Array.from(boxes)) {
          const r = b.getBoundingClientRect()
          if (r.width <= 0 || r.height <= 0) continue
          minX = Math.min(minX, r.left - hostRect.left)
          minY = Math.min(minY, r.top - hostRect.top)
          maxX = Math.max(maxX, r.right - hostRect.left)
          maxY = Math.max(maxY, r.bottom - hostRect.top)
        }
        if (Number.isFinite(minX) && maxX > minX && maxY > minY) {
          rect = {
            x: minX,
            y: minY,
            width: maxX - minX,
            height: maxY - minY,
            nonce: sheenCounter++,
          }
          opts.onCopySheen(rect)
          return
        }
      }
    }
    rect = {
      x: 8,
      y: 8,
      width: Math.max(40, hostRect.width - 16),
      height: Math.max(24, hostRect.height - 16),
      nonce: sheenCounter++,
    }
    opts.onCopySheen(rect)
  }

  function doCopySelection() {
    const text = term.getSelection()
    if (!text) return
    fireCopySheen()
    void copyText(text).then((ok) => say(ok ? '已复制 ' + text.length + ' 字' : '复制失败'))
    try {
      term.focus()
    } catch {
      /* ignore */
    }
  }

  // REX-39: Client-side 0-RTT Vim Copy Mode
  const copyMode = new VimCopyModeController(term, {
    onChange: (st) => {
      opts.onCopyModeChange?.(st)
      emitCopyBlockOverlay()
      emitCursorMetric()
    },
    onYank: (text) => {
      fireCopySheen(computeCopyBlockOverlay())
      say(`已复制 ${text.length} 字`)
    },
    onExit: () => {
      opts.onCopyBlockOverlay?.(null)
      if (focused) {
        try {
          term.focus()
        } catch {
          /* ignore */
        }
      }
      emitCursorMetric()
    },
  })

  function boxDims() {
    if (!fit || !host.clientHeight || !host.clientWidth) return null
    const p = fit.proposeDimensions()
    if (!p || !Number.isFinite(p.cols) || !Number.isFinite(p.rows)) return null
    return {
      cols: Math.max(COLS_MIN, Math.min(COLS_MAX, Math.floor(p.cols))),
      rows: Math.max(ROWS_MIN, Math.min(ROWS_MAX, Math.floor(p.rows))),
    }
  }

  // REX-37: 0-RTT local reflow — ALWAYS fit visible terminal to its browser box on the
  // very frame it resizes (do NOT wait for focus or server round-trip).
  const localGeom = () => boxDims() || (farSure && far ? far : null)

  function setGeom(g: { cols: number; rows: number } | null) {
    if (!g) return
    if (term.cols !== g.cols || term.rows !== g.rows) {
      term.resize(g.cols, g.rows)
    }
    const box = boxDims()
    host.classList.toggle('scroll', !!box && (g.cols > box.cols || g.rows > box.rows))
    emitCursorMetric()
    emitCopyBlockOverlay()
  }

  // Remote PTY resize is gated on owner status (focused pane claims 'take' ownership).
  function fitGeom() {
    if (s.pane != null) return
    const box = boxDims()
    if (box) setGeom(box) // 0-RTT local reflow even when unfocused!
    if (!s.writable || !box) return
    if (!focused || (typeof document !== 'undefined' && document.hidden)) return

    // Notify server Per-Block Ownership Queue (REX-08 / REX-37)
    kws.ownBlock(s.node_ip, s.name, 'take', {
      cols: box.cols,
      rows: box.rows,
      pixel_w: Math.round(host.clientWidth),
      pixel_h: Math.round(host.clientHeight),
    })

    if (!far) return
    const key = box.cols + 'x' + box.rows
    if (box.cols === far.cols && box.rows === far.rows) return
    if (geomBusy || key === geomAsked) return
    geomAsked = key
    geomBusy = true
    borrowed = true
    kPost('resize', { node_ip: s.node_ip, name: s.name, cols: box.cols, rows: box.rows, window: s.window })
      .catch((e: Error) => {
        geomAsked = ''
        say('贴合失败（可滚动看全）：' + e.message)
      })
      .finally(() => {
        geomBusy = false
      })
  }

  function release() {
    const box = boxDims() || far
    geomAsked = ''
    kws.ownBlock(s.node_ip, s.name, 'disown')
    if (s.pane != null || !borrowed || !box || !s.writable) {
      borrowed = false
      return
    }
    borrowed = false
    kPost('resize', { node_ip: s.node_ip, name: s.name, cols: box.cols, rows: box.rows, auto: true, window: s.window }).catch(() => {})
  }

  function reconcilePredictedEcho() {
    if (predictedEchoCols <= 0) return
    const eraseCols = Math.min(predictedEchoCols, term.buffer.active.cursorX)
    if (eraseCols > 0) {
      term.write('\b \b'.repeat(eraseCols))
    }
    predictedEchoCols = 0
  }

  function writeTerminalOutput(data: Uint8Array | string) {
    reconcilePredictedEcho()
    if (forceThemePaletteGet() && activeThemeMeta) {
      const str = typeof data === 'string' ? data : utf8Decoder.decode(data, { stream: true })
      term.write(remapAnsiToThemePalette(str, activeThemeMeta))
    } else {
      term.write(data)
    }
    emitCursorMetric()
  }

  function applyDecodedSnapshot(snap: DecodedSnapshot, seq: number) {
    if (disposed) return
    far = { cols: snap.cols, rows: snap.rows }
    farSure = true

    // Preserve bit 5 (SNAPSHOT_MODE_CANONICAL_ECHO) in normal cooked mode when backend doesn't
    // populate bit 5; immediately disable on alt-screen or TUI mouse modes.
    const isAltOrMouse =
      (snap.modeBits & (SNAPSHOT_MODE_ALT_SCREEN | SNAPSHOT_MODE_MOUSE_ANY)) !== 0
    if (isAltOrMouse) {
      modeBits = snap.modeBits & ~SNAPSHOT_MODE_CANONICAL_ECHO
      predictedEchoCols = 0
    } else if ((snap.modeBits & SNAPSHOT_MODE_CANONICAL_ECHO) !== 0) {
      modeBits = snap.modeBits
    } else {
      modeBits = snap.modeBits | SNAPSHOT_MODE_CANONICAL_ECHO
    }

    // Check fresh-attach reset BEFORE updating lastSeq so manual reload() resets stale buffer
    const shouldReset = pendingGapReset || (!got && lastSeq === 0)
    if (seq > lastSeq) lastSeq = seq
    if (shouldReset) {
      pendingGapReset = false
      predictedEchoCols = 0
      term.reset()
    }
    setGeom(localGeom())

    // Write scrollback BEFORE viewport so full history restores cleanly in xterm scrollback buffer
    if (snap.scrollback.byteLength > 0) {
      writeTerminalOutput(snap.scrollback)
      got += snap.scrollback.byteLength
      if (
        snap.viewport.byteLength > 0 &&
        snap.scrollback[snap.scrollback.byteLength - 1] !== 0x0a
      ) {
        term.write('\r\n')
      }
    }
    if (snap.viewport.byteLength > 0) {
      writeTerminalOutput(snap.viewport)
      got += snap.viewport.byteLength
    }
    markReady()
    fitGeom()
  }

  function applyTerm(f: Frame) {
    const cols = Math.max(2, f.cols | 0)
    const rows = Math.max(2, f.rows | 0)
    far = { cols, rows }
    if (!f.prime) farSure = true
    setGeom(localGeom())
    let out = '\x1b[?25l'
    if (f.kind === 'full') {
      term.reset()
      out += f.text || ''
    } else {
      const k = Math.max(0, Math.min(rows, f.scroll! | 0))
      if (k) out += `\x1b[m\x1b[${rows};1H` + '\n'.repeat(k)
      for (const row of f.dirty || []) out += `\x1b[m\x1b[${(row[0] | 0) + 1};1H${row[1]}\x1b[K`
    }
    out += `\x1b[m\x1b[${(f.cy | 0) + 1};${(f.cx | 0) + 1}H`
    writeTerminalOutput(out + (f.cvis ? '\x1b[?25h' : ''))
    if (f.kind === 'full') fitGeom()
    say(f.state || '')
    if (!f.prime) markReady()
  }

  const echoable = (d: string) => {
    if (typeof d !== 'string' || !d) return false
    for (let i = 0; i < d.length; i++) {
      const code = d.charCodeAt(i)
      if (code <= 0x1f || code === 0x7f) return false
    }
    return true
  }

  function canonicalPredictiveEchoCols(data: string): number {
    if (!predictiveEchoGet()) return 0
    if (wire !== 'bytes') return 0
    if (term.buffer.active.type !== 'normal') return 0
    if ((modeBits & SNAPSHOT_MODE_ALT_SCREEN) !== 0) return 0
    if ((modeBits & SNAPSHOT_MODE_MOUSE_ANY) !== 0) return 0
    if ((modeBits & SNAPSHOT_MODE_CANONICAL_ECHO) === 0) return 0
    if (data.length > 64) return 0
    const cols = measureEchoColumns(data)
    if (cols <= 0) return 0
    // Never predictively echo across right-edge wrap boundary so backspace reconciliation is exact
    if (term.buffer.active.cursorX + cols >= term.cols) return 0
    return cols
  }

  function ctrlify(str: string): string {
    if (!str) return str
    const c = str.codePointAt(0)!
    let cc = -1
    if (c >= 97 && c <= 122) cc = c - 96
    else if (c >= 64 && c <= 95) cc = c - 64
    else if (c === 63) cc = 127
    return cc >= 0 ? String.fromCharCode(cc) + str.slice(1) : str
  }

  // REX-41: Deduplicate mouse motion within the same character cell & duplicate focus reports.
  function shouldDropDuplicateReport(data: string): boolean {
    // Focus in/out CSI I / CSI O
    if (data === '\x1b[I') {
      if (lastFocusSent === true) return true
      lastFocusSent = true
      return false
    }
    if (data === '\x1b[O') {
      if (lastFocusSent === false) return true
      lastFocusSent = false
      return false
    }
    // Shift-hold mouse bypass: suppress any xterm mouse escape report while Shift is held
    if (shiftHeld && (data.startsWith('\x1b[<') || data.startsWith('\x1b[M'))) {
      return true
    }
    // SGR mouse motion deduplication: ESC [ < Pb ; Px ; Py M where bit 5 (32) = motion
    if (data.startsWith('\x1b[<') && data.endsWith('M')) {
      const m = data.slice(3, -1).match(/^(\d+);(\d+);(\d+)$/)
      if (m) {
        const pb = parseInt(m[1], 10)
        if ((pb & 32) !== 0) {
          const motionKey = `${pb}:${m[2]}:${m[3]}`
          if (motionKey === lastMouseMotionKey) return true
          lastMouseMotionKey = motionKey
        } else {
          lastMouseMotionKey = ''
        }
      }
    }
    return false
  }

  function input(data: string) {
    if (!focused || !s.writable || typeof data !== 'string' || !data) return
    if (copyMode.isActive()) return
    if (shouldDropDuplicateReport(data)) return

    // If user presses Esc while disconnected and keys are buffered, clear the offline buffer
    if (data === '\x1b' && !kws.connected() && inputQueue.length > 0) {
      clearInputQueue()
      return
    }

    markActed(s.node_ip + '/' + s.name)
    if (ctrlArmed) {
      data = ctrlify(data)
      ctrlArmed = false
      onCtrl(false)
    }

    const cps = [...data]
    if (wire === 'screen' && echoable(data) && cps.length <= 256) {
      term.write(data)
    } else {
      const predCols = canonicalPredictiveEchoCols(data)
      if (predCols > 0) {
        term.write(data)
        predictedEchoCols += predCols
      }
    }

    inputQueue.push({
      clientSeq: 0,
      data,
      inflight: false,
      sentAt: Date.now(),
    })
    emitQueued()
    pumpInput()
  }

  function clearInputQueue() {
    if (inputQueue.length === 0) return
    inputQueue = []
    reconcilePredictedEcho()
    emitQueued()
    say('已清空待发按键缓存')
  }

  // REX-35: WS pipelined input queue that NEVER drops buffered keystrokes on transient error.
  function pumpInput() {
    if (disposed || !s.writable || inputQueue.length === 0) return

    // Prefer pipelined WS v3 input when socket is connected and on byte stream
    if (wire === 'bytes' && kws.connected() && (kws.protocolVersion() >= 3 || kws.hasServerCap('ws_term_input'))) {
      let inflightCount = inputQueue.filter((it) => it.inflight).length
      for (const item of inputQueue) {
        if (inflightCount >= MAX_WS_INFLIGHT) break
        if (item.inflight) continue
        const seq = kws.sendTermInput(id, s.node_ip, s.name, item.data, {
          window: s.window,
          pane: s.pane,
          clientSeq: item.clientSeq || undefined,
        })
        if (seq > 0) {
          item.clientSeq = seq
          item.inflight = true
          item.sentAt = Date.now()
          inflightCount++
        } else {
          break
        }
      }
      return
    }

    // Fallback: HTTP kPost('input') for v2 servers or SSE mode — preserving queue on error!
    if (httpSending) return
    if (!kws.isOnline()) return

    // Merge contiguous non-inflight items up to INPUT_BATCH_CODEPOINTS
    const batchItems: PendingInput[] = []
    let hexParts: string[] = []
    for (const item of inputQueue) {
      if (item.inflight) continue
      const cps = [...item.data]
      if (hexParts.length > 0 && hexParts.length + cps.length > INPUT_BATCH_CODEPOINTS) break
      item.inflight = true
      batchItems.push(item)
      for (const ch of cps) hexParts.push(ch.codePointAt(0)!.toString(16))
      if (hexParts.length >= INPUT_BATCH_CODEPOINTS) break
    }
    if (batchItems.length === 0) return

    httpSending = true
    const tap = wire === 'bytes'
    kPost<any>('input', {
      node_ip: s.node_ip,
      name: s.name,
      hex: hexParts.join(' '),
      window: s.window,
      pane: s.pane,
      ...(tap ? { echo: false } : {}),
    })
      .then((d) => {
        const sentSet = new Set(batchItems)
        inputQueue = inputQueue.filter((it) => !sentSet.has(it))
        emitQueued()
        if (!tap) {
          echo(d)
          return
        }
        if (!d.ok) say('按键没落下去：' + (d.error || ''))
      })
      .catch((e: Error) => {
        // REX-35: NEVER drop buffered keystrokes on error! Mark not-inflight and retry.
        for (const item of batchItems) item.inflight = false
        emitQueued()
        say('网络异常，按键已缓存重试：' + e.message)
        if (!httpRetryTimer && !disposed) {
          httpRetryTimer = setTimeout(() => {
            httpRetryTimer = 0
            pumpInput()
          }, 1500)
        }
      })
      .finally(() => {
        httpSending = false
        if (inputQueue.some((it) => !it.inflight)) pumpInput()
      })
  }

  function echo(d: any) {
    if (!d || !d.ok) {
      resub()
      return
    }
    applyTerm({
      kind: 'rows',
      dirty: String(d.output || '')
        .split('\n')
        .map((ln: string, i: number) => [i, ln] as [number, string]),
      cols: d.cols,
      rows: d.rows,
      cx: d.cursor_x,
      cy: d.cursor_y,
      cvis: d.cursor_vis,
      state: d.state,
    })
  }

  function handleApcEvent(ev: Record<string, unknown>) {
    const kind = String(ev.type || ev.t || '')
    if (kind === 'resize') {
      const cols = Number(ev.cols)
      const rows = Number(ev.rows)
      if (cols >= 2 && rows >= 2) {
        far = { cols, rows }
        farSure = true
        setGeom(localGeom())
      }
    } else if (kind === 'theme') {
      const bg = typeof ev.bg === 'string' ? ev.bg : typeof ev.background === 'string' ? ev.background : null
      opts.onProgramBgChange?.(bg)
    } else if (kind === 'osc7501' || kind === 'activity') {
      if (Array.isArray(ev.records)) {
        opts.onActivityEvent?.(ev.records as ActivityRecord[])
      }
    } else if (kind === 'child_exited') {
      const code = typeof ev.exit_code === 'number' ? ev.exit_code : null
      say(code !== null ? `进程已退出 (code ${code})` : '进程已退出')
    }
  }

  function handleBinaryFrame(frame: DecodedBinaryFrame) {
    if (disposed) return
    if (wdog) {
      clearTimeout(wdog)
      wdog = 0
    }

    switch (frame.ftype) {
      case FTYPE_TERM_DATA: {
        if (frame.seq > lastSeq) lastSeq = frame.seq
        if (pendingGapReset) {
          pendingGapReset = false
          term.reset()
        }
        tapFresh = false
        errRetries = 0
        got += frame.payload.byteLength
        emitWaiting(null)
        say('')
        writeTerminalOutput(frame.payload)
        markReady()
        break
      }
      case FTYPE_TERM_SNAPSHOT: {
        errRetries = 0
        tapFresh = false
        emitWaiting(null)
        say('')
        const syncSnap = decodeSnapshotSync(frame.payload)
        if (syncSnap) {
          applyDecodedSnapshot(syncSnap, frame.seq)
        } else {
          void decodeSnapshot(frame.payload)
            .then((snap) => {
              if (snap) applyDecodedSnapshot(snap, frame.seq)
            })
            .catch(() => {
              /* reject corrupt/oversized snapshots safely */
            })
        }
        break
      }
      case FTYPE_TERM_RESUME_ACK: {
        const info = decodeUtf8Json<{ resumed?: boolean; cols?: number; rows?: number }>(frame.payload)
        if (frame.seq > lastSeq) lastSeq = frame.seq
        tapFresh = false
        pendingGapReset = false
        errRetries = 0
        emitWaiting(null)
        say('')
        if (info && typeof info.cols === 'number' && typeof info.rows === 'number') {
          far = { cols: Math.max(2, info.cols | 0), rows: Math.max(2, info.rows | 0) }
          farSure = true
          setGeom(localGeom())
        }
        markReady()
        break
      }
      case FTYPE_TERM_SEQ_GAP: {
        // REX-34: ONLY call term.reset() on TERM_SEQ_GAP!
        pendingGapReset = true
        predictedEchoCols = 0
        term.reset()
        break
      }
      case FTYPE_TERM_APC_EVENT: {
        // REX-34 & §7 #3: Strictly verify 64-bit BigInt APC nonce before trusting event!
        const verified = decodeApcEvent(frame.payload, kws.apcNonce())
        if (verified) handleApcEvent(verified)
        break
      }
      default:
        break
    }
  }

  function clearSseRecovery() {
    if (sseRecoveryTimer) {
      clearInterval(sseRecoveryTimer)
      sseRecoveryTimer = 0
    }
  }

  function subscribe(isResume = false) {
    unsub()
    clearSseRecovery()
    if (!isResume) {
      got = 0
      lastSeq = 0
      farSure = false
      far = null
    }
    downs = 0
    tapFresh = true
    wire = 'bytes'

    if (typeof WebSocket !== 'function') {
      subScreen()
      return
    }

    if (!kws.isOnline()) {
      emitWaiting({
        visible: true,
        mode: 'offline',
        reason: 'No internet connection',
        detail: '等待网络恢复，可自由滚动查看本地历史',
        canRetry: true,
      })
    }

    stream = { kind: 'ws', id }
    const seen = () => {
      if (wdog) {
        clearTimeout(wdog)
        wdog = 0
      }
    }
    const degradeToScreen = (msg: string) => {
      seen()
      kws.unsub(id)
      stream = null
      subScreen()
      say(msg)
      // REX-36: Never permanently lock into SSE — auto-probe WS recovery every 15s!
      clearSseRecovery()
      sseRecoveryTimer = setInterval(() => {
        if (disposed || pausedForHidden || wire !== 'screen') {
          clearSseRecovery()
          return
        }
        if (kws.isOnline()) {
          subscribe(lastSeq > 0)
        }
      }, SSE_RECOVERY_MS)
    }

    wdog = setTimeout(() => {
      if (!got && stream && (stream as any).id === id) {
        degradeToScreen('实时流无响应，临时切换抓屏（15s 后自动恢复）')
      }
    }, 5000)

    const geom = (m: any) => {
      seen()
      far = { cols: Math.max(2, m.cols | 0), rows: Math.max(2, m.rows | 0) }
      farSure = true
      setGeom(localGeom())
      fitGeom()
    }

    kws.sub(id, s.node_ip, s.name, {
      window: s.window,
      pane: s.pane,
      binary: true,
      getSinceSeq: () => lastSeq,
      onBinaryFrame: handleBinaryFrame,
      prime: (d) => {
        seen()
        if (got) return
        applyTerm({
          kind: 'full',
          text: d.text || '',
          cols: d.cols,
          rows: d.rows,
          cx: d.cx,
          cy: d.cy,
          cvis: true,
          state: d.state || '连接中…',
          prime: true,
        })
      },
      hello: geom,
      geom,
      seq_gap: () => {
        pendingGapReset = true
        term.reset()
      },
      term_input_ack: (ack) => {
        const cseq = Number(ack.client_seq)
        if (cseq > 0) {
          inputQueue = inputQueue.filter((it) => it.clientSeq !== cseq)
          emitQueued()
          if (ack.ok === false && ack.error) {
            say('按键被拒：' + String(ack.error))
          }
          pumpInput()
        }
      },
      out: (d) => {
        seen()
        const raw = atob(d.b64 || '')
        if (!raw) return
        const u8 = new Uint8Array(raw.length)
        for (let i = 0; i < raw.length; i++) u8[i] = raw.charCodeAt(i) & 0xff
        const frameSeq = typeof d.seq === 'number' ? d.seq : 0
        // REX-34: Only reset on fresh attach (no prior seq) or explicit seq_gap!
        if (pendingGapReset || (tapFresh && lastSeq === 0 && got === 0)) {
          pendingGapReset = false
          term.reset()
        }
        tapFresh = false
        if (frameSeq > lastSeq) lastSeq = frameSeq
        got += u8.length
        errRetries = 0
        emitWaiting(null)
        say('')
        writeTerminalOutput(u8)
        markReady()
      },
      err: (m) => {
        if (!(stream && (stream as any).id === id)) return
        const errMsg = String(m.error || '实时流中断')
        if (!got) {
          degradeToScreen('字节流起不来，临时抓屏（自动恢复中）：' + errMsg)
          return
        }
        kws.unsub(id)
        stream = null
        if (disposed || pausedForHidden) return
        // REX-36: Keep retrying WS with Waiting Cover instead of permanently locking to SSE!
        const delay = Math.min(600 * 2 ** Math.min(errRetries, 4), 8000)
        errRetries += 1
        emitWaiting({
          visible: true,
          mode: 'reconnecting',
          reason: '流连接中断，正在重连…',
          detail: errMsg,
          canRetry: true,
        })
        say('连接中断，重连中…')
        retryTimer = setTimeout(() => {
          retryTimer = 0
          if (!disposed && !stream && !pausedForHidden) subscribe(true)
        }, delay)
      },
      end: () => {
        if (stream && (stream as any).id === id && !got) {
          degradeToScreen('字节流中断，临时抓屏（自动恢复中）')
        }
      },
      _offline: () => {
        emitWaiting({
          visible: true,
          mode: 'offline',
          reason: 'No internet connection',
          detail: '离线状态，仍可滚动查看历史输出',
          canRetry: true,
        })
      },
      _online: () => {
        emitWaiting({
          visible: true,
          mode: 'reconnecting',
          reason: '网络已恢复，正在重连…',
          canRetry: true,
        })
      },
      _down: (reason) => {
        if (!(stream && (stream as any).id === id)) return
        tapFresh = true
        downs += 1
        // Mark any inflight WS inputs as ready to retry upon reconnect (deduped by client_seq)
        for (const item of inputQueue) item.inflight = false
        emitQueued()
        const isOffline = !kws.isOnline() || reason === 'No internet connection'
        emitWaiting({
          visible: true,
          mode: isOffline ? 'offline' : 'reconnecting',
          reason: isOffline ? 'No internet connection' : reason || '断线重连中…',
          detail: '本地历史可自由滚动',
          canRetry: true,
        })
        say(isOffline ? '无网络连接' : '断线重连中…')
      },
      _up: () => {
        tapFresh = true
        // Re-claim or request block ownership on reconnect
        const box = boxDims()
        if (box) {
          kws.ownBlock(s.node_ip, s.name, focused ? 'take' : 'request', {
            cols: box.cols,
            rows: box.rows,
            pixel_w: Math.round(host.clientWidth),
            pixel_h: Math.round(host.clientHeight),
          })
        }
        // Flush any buffered offline keystrokes in exact order
        pumpInput()
      },
    })
  }

  function subScreen() {
    wire = 'screen'
    const url =
      `/api/kore/stream?node_ip=${encodeURIComponent(s.node_ip)}&name=${encodeURIComponent(s.name)}&lines=400&mode=term` +
      (s.window != null ? `&window=${s.window}` : '') +
      (s.pane != null ? `&pane=${s.pane}` : '') +
      (TOKEN ? `&token=${encodeURIComponent(TOKEN)}` : '')
    const es = new EventSource(withBase(url))
    stream = es
    es.addEventListener('term', (ev) => {
      emitWaiting(null)
      applyTerm(JSON.parse((ev as MessageEvent).data))
    })
    es.addEventListener('err', () => say('读取失败'))
    es.onerror = () => {
      emitWaiting({
        visible: true,
        mode: 'degraded',
        reason: '抓屏流断线重连中…',
        canRetry: true,
      })
      say('断线重连中…')
    }
  }

  function unsub() {
    if (wdog) {
      clearTimeout(wdog)
      wdog = 0
    }
    if (retryTimer) {
      clearTimeout(retryTimer)
      retryTimer = 0
    }
    clearSseRecovery()
    if (stream) {
      if ((stream as any).kind === 'ws') kws.unsub((stream as any).id)
      else (stream as EventSource).close()
      stream = null
    }
    wire = ''
  }

  function resub() {
    subscribe(lastSeq > 0)
  }

  function jumpPrompt(dir: 'prev' | 'next'): boolean {
    if (promptMarks.length === 0) return false
    const buf = term.buffer.active
    const curLine = buf.viewportY
    if (dir === 'prev') {
      for (let i = promptMarks.length - 1; i >= 0; i--) {
        if (promptMarks[i] < curLine) {
          term.scrollToLine(promptMarks[i])
          return true
        }
      }
      term.scrollToLine(promptMarks[0])
      return true
    }
    for (let i = 0; i < promptMarks.length; i++) {
      if (promptMarks[i] > curLine) {
        term.scrollToLine(promptMarks[i])
        return true
      }
    }
    term.scrollToBottom()
    return true
  }

  function installTerminalProtocols() {
    // 1. Custom keyboard handling: Copy Mode, global Kore shortcuts, OSC 133 prompt jump, Cmd+C/Ctrl+C, Shift tracking
    term.attachCustomKeyEventHandler((ev) => {
      shiftHeld = ev.shiftKey
      if (copyMode.isActive()) {
        // Always suppress xterm PTY processing while Copy Mode is active;
        // un-stopped shortcuts (e.g. ⇧⌘C / Ctrl+Shift+C) bubble cleanly to App.tsx.
        copyMode.handleKeyEvent(ev)
        return false
      }
      if (ev.type !== 'keydown') return true

      // Esc clears buffered offline keys if WS is disconnected
      if (ev.key === 'Escape' && !kws.connected() && inputQueue.length > 0) {
        clearInputQueue()
        return false
      }

      // REX-38: OSC 133 Prompt Jump (Cmd+Up/Down on macOS without Alt, or Ctrl+Shift+Up/Down)
      // Must NOT steal Alt+Ctrl/Meta+ArrowUp/Down used for directional pane focus!
      if (
        (ev.metaKey && !ev.altKey && !ev.ctrlKey && !ev.shiftKey) ||
        (ev.ctrlKey && ev.shiftKey && !ev.altKey && !ev.metaKey)
      ) {
        if (ev.key === 'ArrowUp') {
          if (jumpPrompt('prev')) {
            ev.preventDefault()
            return false
          }
        } else if (ev.key === 'ArrowDown') {
          if (jumpPrompt('next')) {
            ev.preventDefault()
            return false
          }
        }
      }

      // Let all global Kore shortcuts (⌘F, ⌘K, ⌘P, ⌘., ⌘`, ⌘Y, ⇧⌘T, ⇧⌘C, Alt+Mod+Arrows/Enter/M/[/],
      // Meta+D/Shift+D, Ctrl+Shift+D, Ctrl/Meta+Shift+B leader, Ctrl+Alt+I/Control+Meta+I, etc.)
      // bubble cleanly to App.tsx without xterm swallowing them!
      if (isGlobalKoreShortcut(ev)) {
        return false
      }

      // Bare Cmd+C / Ctrl+C (without Shift) copies when selection exists; otherwise Ctrl+C sends SIGINT
      if (
        (ev.key || '').toLowerCase() === 'c' &&
        (ev.ctrlKey || ev.metaKey) &&
        !ev.shiftKey &&
        !ev.altKey
      ) {
        if (term.hasSelection()) {
          doCopySelection()
          return false
        }
      }
      return true
    })

    // 2. DEC private mode tracking (mouse modes, alt-screen)
    const MOUSE_MODES = new Set([1000, 1001, 1002, 1003, 1005, 1006, 1015, 1016])
    const handleDecMode = (enable: boolean) => (params: (number | number[])[]) => {
      for (const p of params) {
        const n = Array.isArray(p) ? p[0] : p
        if (n === 1049 || n === 1047 || n === 47) {
          if (enable) {
            modeBits |= SNAPSHOT_MODE_ALT_SCREEN
            modeBits &= ~SNAPSHOT_MODE_CANONICAL_ECHO
            predictedEchoCols = 0
          } else {
            modeBits &= ~SNAPSHOT_MODE_ALT_SCREEN
            if ((modeBits & SNAPSHOT_MODE_MOUSE_ANY) === 0) {
              modeBits |= SNAPSHOT_MODE_CANONICAL_ECHO
            }
          }
        }
        if (MOUSE_MODES.has(n)) {
          if (enable) {
            modeBits |= SNAPSHOT_MODE_MOUSE_ANY
            modeBits &= ~SNAPSHOT_MODE_CANONICAL_ECHO
            predictedEchoCols = 0
          } else {
            modeBits &= ~SNAPSHOT_MODE_MOUSE_ANY
            if ((modeBits & SNAPSHOT_MODE_ALT_SCREEN) === 0) {
              modeBits |= SNAPSHOT_MODE_CANONICAL_ECHO
            }
          }
        }
      }
      // In 'native' mode (default per REX-38), pass DEC mouse tracking to fullscreen TUIs;
      // in 'select' mode, swallow DEC mouse tracking so bare drags select text.
      if (mouseModeGet() === 'native') return false
      let hit = false
      for (const p of params) {
        const n = Array.isArray(p) ? p[0] : p
        if (MOUSE_MODES.has(n)) hit = true
        else return false
      }
      return hit
    }
    term.parser.registerCsiHandler({ prefix: '?', final: 'h' }, handleDecMode(true) as any)
    term.parser.registerCsiHandler({ prefix: '?', final: 'l' }, handleDecMode(false) as any)

    // 3. REX-38: OSC 133 Semantic Prompt Marks (A = prompt start, C = command start)
    term.parser.registerOscHandler(133, (data) => {
      const code = data.charAt(0)
      if (code === 'A' || code === 'C') {
        const line = term.buffer.active.baseY + term.buffer.active.cursorY
        if (promptMarks.length === 0 || promptMarks[promptMarks.length - 1] !== line) {
          promptMarks.push(line)
          if (promptMarks.length > MAX_PROMPT_MARKS) promptMarks.shift()
        }
      }
      return false
    })

    // 4. REX-38 / Sec H-5: Separated OSC 52 Clipboard Permission Gate (write vs read)
    // Clicking "Always Allow" on a clipboard write NEVER authorizes OSC 52;c;? clipboard reads.
    term.parser.registerOscHandler(52, (data) => {
      const semi = data.indexOf(';')
      if (semi < 0) return true
      const payload = data.slice(semi + 1)

      if (payload === '?') {
        const readPolicy = osc52ReadPolicyGet()
        if (readPolicy === 'deny') return true
        const performRead = async () => {
          try {
            const clip = (await navigator.clipboard?.readText?.()) ?? ''
            const b64 = encodeBase64Utf8(clip)
            input(`\x1b]52;c;${b64}\x07`)
          } catch {
            /* clipboard read denied by browser */
          }
        }
        // Read NEVER supports sticky 'allow' — always prompt when readPolicy === 'ask'
        if (opts.onOsc52Prompt) {
          opts.onOsc52Prompt({
            id: osc52ReqCounter++,
            kind: 'read',
            respond: (allow, remember) => {
              if (remember === 'deny') osc52ReadPolicySet('deny')
              if (allow) void performRead()
            },
          })
        }
        return true
      }

      const writePolicy = osc52WritePolicyGet()
      if (writePolicy === 'deny') return true

      const decoded = decodeBase64Utf8(payload)
      if (decoded === null) return true
      if (writePolicy === 'allow') {
        fireCopySheen()
        void copyText(decoded)
        return true
      }
      if (opts.onOsc52Prompt) {
        opts.onOsc52Prompt({
          id: osc52ReqCounter++,
          kind: 'write',
          preview: decoded.slice(0, 120),
          respond: (allow, remember) => {
            if (remember === 'allow' || remember === 'deny') {
              osc52WritePolicySet(remember)
            }
            if (allow) {
              fireCopySheen()
              void copyText(decoded)
            }
          },
        })
      }
      return true
    })

    // 5. REX-42 seam: OSC 11 background color detection for Fill-with-program-colors
    term.parser.registerOscHandler(11, (data) => {
      if (data === '?') return false
      const hex = parseOscColorToHex(data)
      if (hex) opts.onProgramBgChange?.(hex)
      return false
    })
  }

  // --- mount ---
  term.open(host)

  // Track Shift key globally while pointer interacts with terminal for Shift-hold mouse bypass
  const onShiftKey = (ev: KeyboardEvent) => {
    shiftHeld = ev.shiftKey
  }
  const onPointerDown = (ev: PointerEvent) => {
    shiftHeld = ev.shiftKey
  }
  window.addEventListener('keydown', onShiftKey, { passive: true })
  window.addEventListener('keyup', onShiftKey, { passive: true })
  host.addEventListener('pointerdown', onPointerDown, { capture: true, passive: true })

  // Mobile touch scroll: single-finger vertical drags translate to scrollLines so mobile
  // users can smoothly scroll scrollback even while WaitingCover is active.
  let touchY: number | null = null
  let touchAccum = 0
  let touchMoved = false
  const cellPx = () => (term.rows ? host.clientHeight / term.rows : 0) || 18
  const onTouchStart = (e: TouchEvent) => {
    if (e.touches.length !== 1) return void (touchY = null)
    touchY = e.touches[0].clientY
    touchAccum = 0
    touchMoved = false
  }
  const onTouchMove = (e: TouchEvent) => {
    if (touchY === null || e.touches.length !== 1) return
    const y = e.touches[0].clientY
    touchAccum += y - touchY
    touchY = y
    if (!touchMoved && Math.abs(touchAccum) < 6) return
    touchMoved = true
    const h = cellPx()
    const lines = Math.trunc(touchAccum / h)
    if (lines !== 0) {
      term.scrollLines(-lines)
      touchAccum -= lines * h
    }
    if (e.cancelable) e.preventDefault()
  }
  const endTouch = () => void (touchY = null)
  host.addEventListener('touchstart', onTouchStart, { passive: true })
  host.addEventListener('touchmove', onTouchMove, { passive: false })
  host.addEventListener('touchend', endTouch, { passive: true })
  host.addEventListener('touchcancel', endTouch, { passive: true })
  const teardownDom = () => {
    window.removeEventListener('keydown', onShiftKey)
    window.removeEventListener('keyup', onShiftKey)
    host.removeEventListener('pointerdown', onPointerDown, { capture: true })
    host.removeEventListener('touchstart', onTouchStart)
    host.removeEventListener('touchmove', onTouchMove)
    host.removeEventListener('touchend', endTouch)
    host.removeEventListener('touchcancel', endTouch)
  }

  term.onData(input)
  const cursorDisp = term.onCursorMove(() => emitCursorMetric())
  const renderDisp = term.onRender(() => {
    emitCursorMetric()
    if (copyMode.isActive() && copyMode.getBlockRange()) {
      emitCopyBlockOverlay()
    }
  })

  const core = (term as any)._core
  if (core?.coreService) core.coreService.isCursorInitialized = true

  fit = new FitAddon()
  term.loadAddon(fit)

  try {
    const unicode11 = new Unicode11Addon()
    term.loadAddon(unicode11)
    term.unicode.activeVersion = '11'
  } catch {
    /* keep default unicode table */
  }

  // REX-38: Search & Web Links addons
  try {
    searchAddon = new SearchAddon()
    term.loadAddon(searchAddon)
    searchAddon.onDidChangeResults((res) => {
      opts.onSearchResults?.(res)
    })
  } catch {
    searchAddon = null
  }

  try {
    const webLinks = new WebLinksAddon((_ev, uri) => {
      try {
        window.open(uri, '_blank', 'noopener,noreferrer')
      } catch {
        /* ignore */
      }
    })
    term.loadAddon(webLinks)
  } catch {
    /* ignore */
  }

  function mountWebgl() {
    if (!wantsWebgl() || webgl) return
    try {
      const gl = new WebglAddon()
      gl.onContextLoss(() => {
        webgl = null
        // REX-33: Graceful software fallback + disable expensive backdrop-blur
        markWebglContextLost()
        try {
          gl.dispose()
        } catch {
          /* ignore */
        }
      })
      term.loadAddon(gl)
      webgl = gl
    } catch {
      webgl = null
      markWebglContextLost()
    }
  }
  mountWebgl()

  term.attachCustomWheelEventHandler((ev) => !ev.ctrlKey)
  installTerminalProtocols()
  subscribe(false)
  setGeom(localGeom())

  const ctl: KoreTerminal = {
    focus(domFocus = true) {
      focused = true
      activeFocusedTerminal = ctl
      term.options.disableStdin = !s.writable
      term.options.cursorBlink = !!s.writable
      if (domFocus) {
        try {
          term.focus()
        } catch {
          /* ignore */
        }
      }
      fitGeom()
      emitCursorMetric()
    },
    blur() {
      focused = false
      term.options.disableStdin = true
      term.options.cursorBlink = false
      // REX-35: Do NOT discard buffered keystrokes on blur!
      emitCursorMetric()
    },
    fit() {
      setGeom(localGeom())
      fitGeom()
    },
    reload() {
      subscribe(false)
      say('重连中…')
    },
    setVisible(nextVisible: boolean) {
      if (visible === nextVisible) return
      visible = nextVisible
      if (!visible) {
        if (!hiddenPauseTimer) {
          hiddenPauseTimer = setTimeout(() => {
            hiddenPauseTimer = 0
            if (!visible && !disposed) {
              pausedForHidden = true
              unsub()
            }
          }, HIDDEN_PAUSE_MS)
        }
      } else {
        if (hiddenPauseTimer) {
          clearTimeout(hiddenPauseTimer)
          hiddenPauseTimer = 0
        }
        if (pausedForHidden && !disposed) {
          pausedForHidden = false
          // REX-37: Instant wake with since_seq zero-flicker catchup
          subscribe(lastSeq > 0)
        }
        setGeom(localGeom())
        if (focused) fitGeom()
      }
    },
    send(data: string) {
      input(data)
    },
    setCtrl(on: boolean) {
      ctrlArmed = !!on
      onCtrl(ctrlArmed)
    },
    getSelection() {
      try {
        return term.getSelection() || ''
      } catch {
        return ''
      }
    },
    clearSelection() {
      try {
        term.clearSelection()
      } catch {
        /* ignore */
      }
    },
    clearInputQueue,
    retryConnection() {
      errRetries = 0
      emitWaiting({
        visible: true,
        mode: 'reconnecting',
        reason: '正在重新连接…',
        canRetry: false,
      })
      kws.forceReconnect()
      subscribe(lastSeq > 0)
    },
    searchFindNext(query: string, searchOpts?: ISearchOptions): boolean {
      if (!searchAddon || !query) return false
      return searchAddon.findNext(query, {
        decorations: {
          matchBackground: '#524921',
          matchBorder: '#b89f38',
          matchOverviewRuler: '#d4b84a',
          activeMatchBackground: '#d97706',
          activeMatchBorder: '#fbbf24',
          activeMatchColorOverviewRuler: '#f59e0b',
        },
        ...searchOpts,
      })
    },
    searchFindPrev(query: string, searchOpts?: ISearchOptions): boolean {
      if (!searchAddon || !query) return false
      return searchAddon.findPrevious(query, {
        decorations: {
          matchBackground: '#524921',
          matchBorder: '#b89f38',
          matchOverviewRuler: '#d4b84a',
          activeMatchBackground: '#d97706',
          activeMatchBorder: '#fbbf24',
          activeMatchColorOverviewRuler: '#f59e0b',
        },
        ...searchOpts,
      })
    },
    searchClear() {
      try {
        searchAddon?.clearDecorations()
      } catch {
        /* ignore */
      }
    },
    jumpPrompt,
    toggleCopyMode() {
      return copyMode.toggle()
    },
    exitCopyMode() {
      copyMode.exit()
    },
    triggerCopySelection() {
      doCopySelection()
    },
    getCursorMetric() {
      return computeCursorMetric()
    },
    setFont(px: number) {
      if (term.options.fontSize !== px) {
        term.options.fontSize = px
        setGeom(localGeom())
        fitGeom()
      }
    },
    applyRenderer() {
      const want = wantsWebgl()
      if (want && !webgl) {
        mountWebgl()
      } else if (!want && webgl) {
        try {
          webgl.dispose()
        } catch {
          /* ignore */
        }
        webgl = null
      }
    },
    applyMouseMode() {
      if (mouseModeGet() === 'select') {
        try {
          term.write('\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l')
        } catch {
          /* ignore */
        }
      }
    },
    applyTheme() {
      if (disposed) return
      term.options.theme = computeTheme()
      emitCursorMetric()
    },
    dispose() {
      disposed = true
      registry.delete(ctl)
      if (activeFocusedTerminal === ctl) activeFocusedTerminal = null
      if (hiddenPauseTimer) {
        clearTimeout(hiddenPauseTimer)
        hiddenPauseTimer = 0
      }
      if (httpRetryTimer) {
        clearTimeout(httpRetryTimer)
        httpRetryTimer = 0
      }
      unsubTheme()
      try {
        selDisp.dispose()
        cursorDisp.dispose()
        renderDisp.dispose()
      } catch {
        /* ignore */
      }
      teardownDom()
      unsub()
      if (borrowed) release()
      if (webgl) {
        try {
          webgl.dispose()
        } catch {
          /* ignore */
        }
      }
      try {
        term.dispose()
      } catch {
        /* ignore */
      }
    },
  }

  registry.add(ctl)
  return ctl
}
