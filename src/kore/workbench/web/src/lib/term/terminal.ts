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
  cursorShaderGet,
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
  type CursorShaderMode,
} from './settings'
import { isMacPlatform, keybindingsStore } from '@/lib/keybindings'
import {
  relativeLuminance,
  remapAnsiToThemePalette,
  resolveXtermTheme,
  syncTermCssVarsFromTheme,
  type TerminalThemeMeta,
} from './themes'
export { syncTermCssVarsFromTheme }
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
  shader: CursorShaderMode
}

export interface CursorMetricChannel {
  subscribe: (listener: (metric: CursorMetric | null) => void) => () => void
  push: (metric: CursorMetric | null) => void
  getLatest: () => CursorMetric | null
}

export function createCursorMetricChannel(): CursorMetricChannel {
  let latest: CursorMetric | null = null
  const listeners = new Set<(metric: CursorMetric | null) => void>()
  return {
    subscribe(listener) {
      listeners.add(listener)
      if (latest) listener(latest)
      return () => {
        listeners.delete(listener)
      }
    },
    push(metric) {
      latest = metric
      for (const fn of listeners) fn(metric)
    },
    getLatest() {
      return latest
    },
  }
}

export interface CopySheenRect {
  x: number
  y: number
  width: number
  height: number
  nonce: number
  tone: 'light' | 'dark'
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
  insertText(data: string): boolean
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
let lastFocusedTerminalWinId: string | null = null

function recordLastFocusedTerm(winId: string, ctl: KoreTerminal): void {
  activeFocusedTerminal = ctl
  lastFocusedTerminalWinId = winId
  if (typeof window !== 'undefined') {
    ;(window as unknown as { __koreLastFocusedTermWinId?: string }).__koreLastFocusedTermWinId = winId
  }
}

export function getLastFocusedTerminalWinId(): string | null {
  if (typeof window !== 'undefined') {
    const winGlobal = (window as unknown as { __koreLastFocusedTermWinId?: string }).__koreLastFocusedTermWinId
    if (typeof winGlobal === 'string' && winGlobal) return winGlobal
  }
  return lastFocusedTerminalWinId
}

export function focusActiveTerminal(): boolean {
  const target = activeFocusedTerminal || registry.values().next().value || null
  if (!target) return false
  target.focus(true)
  return true
}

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
  const w = window as unknown as {
    __koreGetTermSelection?: () => string
    __koreFocusActiveTerminal?: () => boolean
  }
  w.__koreGetTermSelection = getActiveTerminalSelection
  w.__koreFocusActiveTerminal = focusActiveTerminal
  // Sync --term-bg / --term-fg / data-term-tone on startup AND on Light/Dark mode toggle
  // even when zero terminals are mounted (e.g. Overview, Mobile Light header, QuickTerminal empty state).
  syncTermCssVarsFromTheme(themeIdGet(), getResolvedTheme(), minContrastGet())
  subscribeTheme(() => {
    syncTermCssVarsFromTheme(themeIdGet(), getResolvedTheme(), minContrastGet())
  })
}

export function broadcastTerminalSettings() {
  syncTermCssVarsFromTheme(themeIdGet(), getResolvedTheme(), minContrastGet())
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

  // Allow Shift+Escape to bubble out of xterm so QuickTerminalOverlay closes cleanly.
  if (
    ev.shiftKey &&
    !ev.ctrlKey &&
    !ev.metaKey &&
    !ev.altKey &&
    (ev.key === 'Escape' || ev.code === 'Escape')
  ) {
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
  let resizeDebounceTimer: ReturnType<typeof setTimeout> | 0 = 0
  let retryEnableTimer: ReturnType<typeof setTimeout> | 0 = 0
  let visible = true
  let pausedForHidden = false
  let lastUserInputEventAt = 0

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
    emitCursorMetric(true)
    try {
      onReady()
    } catch {
      /* ignore */
    }
  }

  function computeTheme() {
    const resolvedMode = getResolvedTheme()
    const tid = themeIdGet()
    const contrast = minContrastGet()
    const { meta, xtermTheme } = resolveXtermTheme(tid, {
      resolvedMode,
      minContrast: contrast,
    })
    activeThemeMeta = meta
    syncTermCssVarsFromTheme(tid, resolvedMode, contrast)
    return xtermTheme
  }

  const term = new Terminal({
    allowProposedApi: true,
    convertEol: true,
    cursorBlink: false,
    cursorStyle: 'block',
    cursorWidth: Math.max(1, Math.round(cursorThicknessGet())),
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

  function syncViewportTransparency() {
    const vp = host.querySelector('.xterm-viewport') as HTMLElement | null
    if (vp) vp.style.backgroundColor = 'transparent'
  }

  const unsubTheme = subscribeTheme(() => {
    if (disposed) return
    term.options.theme = computeTheme()
    syncViewportTransparency()
    emitCursorMetric(true)
  })

  const selDisp = term.onSelectionChange(() => {
    if (disposed) return
    try {
      onSelectionChange(term.getSelection() || '')
    } catch {
      /* ignore */
    }
  })

  // Cached screen/cell metrics so cursor updates NEVER trigger 60fps DOM getBoundingClientRect reflows!
  let cachedCellMetrics: { offsetX: number; offsetY: number; cellW: number; cellH: number } | null = null
  let lastEmittedCursor: CursorMetric | null = null

  function refreshCellMetrics(): { offsetX: number; offsetY: number; cellW: number; cellH: number } | null {
    if (disposed || term.cols <= 0 || term.rows <= 0) return null
    const screen = host.querySelector('.xterm-screen') as HTMLElement | null
    if (!screen) return null
    const hostRect = host.getBoundingClientRect()
    const screenRect = screen.getBoundingClientRect()
    if (screenRect.width <= 0 || screenRect.height <= 0) return null
    const cssCell = (term as any)._core?._renderService?.dimensions?.css?.cell as
      | { width?: number; height?: number }
      | undefined
    const cellW =
      cssCell && typeof cssCell.width === 'number' && cssCell.width > 0
        ? cssCell.width
        : screenRect.width / term.cols
    const cellH =
      cssCell && typeof cssCell.height === 'number' && cssCell.height > 0
        ? cssCell.height
        : screenRect.height / term.rows
    cachedCellMetrics = {
      offsetX: screenRect.left - hostRect.left,
      offsetY: screenRect.top - hostRect.top,
      cellW,
      cellH,
    }
    return cachedCellMetrics
  }

  function needsCursorOverlay(): boolean {
    return cursorShaderGet() !== 'off' || cursorThicknessGet() !== 2 || cursorRoundedGet()
  }

  function computeCursorMetric(allowDomMeasure = false): CursorMetric | null {
    if (disposed || term.cols <= 0 || term.rows <= 0) return null
    const metrics = cachedCellMetrics || (allowDomMeasure ? refreshCellMetrics() : null)
    if (!metrics) return null
    const buf = term.buffer.active
    const relY = buf.baseY + buf.cursorY - buf.viewportY
    const inViewport = relY >= 0 && relY < term.rows
    const x = metrics.offsetX + buf.cursorX * metrics.cellW
    const y = metrics.offsetY + relY * metrics.cellH
    const color =
      (typeof term.options.theme?.cursor === 'string' && term.options.theme.cursor) || '#ffcb6b'
    return {
      x,
      y,
      width: metrics.cellW,
      height: metrics.cellH,
      color,
      visible: readyFired && inViewport && focused && !copyMode.isActive(),
      thickness: cursorThicknessGet(),
      rounded: cursorRoundedGet(),
      shader: cursorShaderGet(),
    }
  }

  let cursorEmitScheduled = false
  let cursorEmitForce = false
  function emitCursorMetric(force = false) {
    if (disposed || !opts.onCursorChange) return
    if (!force && !needsCursorOverlay()) return
    if (force) cursorEmitForce = true
    if (cursorEmitScheduled) return
    cursorEmitScheduled = true
    requestAnimationFrame(() => {
      const wasForced = cursorEmitForce
      cursorEmitScheduled = false
      cursorEmitForce = false
      if (disposed) return
      if (!wasForced && !needsCursorOverlay()) return
      const m = computeCursorMetric(wasForced || !cachedCellMetrics)
      if (!m) return
      const prev = lastEmittedCursor
      if (
        !wasForced &&
        prev &&
        Math.abs(prev.x - m.x) < 0.25 &&
        Math.abs(prev.y - m.y) < 0.25 &&
        Math.abs(prev.width - m.width) < 0.25 &&
        Math.abs(prev.height - m.height) < 0.25 &&
        prev.visible === m.visible &&
        prev.color === m.color &&
        prev.thickness === m.thickness &&
        prev.rounded === m.rounded &&
        prev.shader === m.shader
      ) {
        return
      }
      lastEmittedCursor = m
      opts.onCursorChange?.(m)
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

  function currentTerminalTone(): 'light' | 'dark' {
    const bg =
      (typeof term.options.theme?.background === 'string' && term.options.theme.background) ||
      activeThemeMeta?.palette.background ||
      '#141418'
    return relativeLuminance(bg) > 0.45 ? 'light' : 'dark'
  }

  function fireCopySheen(overrideRect?: { x: number; y: number; width: number; height: number } | null) {
    if (!copySheenGet() || !opts.onCopySheen) return
    const tone = currentTerminalTone()
    if (overrideRect && overrideRect.width > 0 && overrideRect.height > 0) {
      opts.onCopySheen({
        x: overrideRect.x,
        y: overrideRect.y,
        width: overrideRect.width,
        height: overrideRect.height,
        nonce: sheenCounter++,
        tone,
      })
      return
    }
    const selEl = host.querySelector('.xterm-selection') as HTMLElement | null
    const hostRect = host.getBoundingClientRect()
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
          opts.onCopySheen({
            x: minX,
            y: minY,
            width: maxX - minX,
            height: maxY - minY,
            nonce: sheenCounter++,
            tone,
          })
          return
        }
      }
    }

    // WebGL2 renderer renders selection on canvas (0 DOM `.xterm-selection div` boxes):
    // compute exact selection bounding box from `term.getSelectionPosition()` × cell metrics!
    const selPos = term.getSelectionPosition()
    const metrics = refreshCellMetrics()
    if (selPos && metrics) {
      const buf = term.buffer.active
      const startRow = Math.min(selPos.start.y, selPos.end.y)
      const endRow = Math.max(selPos.start.y, selPos.end.y)
      const visTop = Math.max(startRow, buf.viewportY)
      const visBot = Math.min(endRow, buf.viewportY + term.rows - 1)
      if (visTop <= visBot) {
        const singleLine = startRow === endRow
        const leftCol = singleLine ? Math.min(selPos.start.x, selPos.end.x) : 0
        const rightCol = singleLine
          ? Math.max(leftCol + 1, Math.max(selPos.start.x, selPos.end.x))
          : term.cols
        opts.onCopySheen({
          x: metrics.offsetX + leftCol * metrics.cellW,
          y: metrics.offsetY + (visTop - buf.viewportY) * metrics.cellH,
          width: Math.max(metrics.cellW, (rightCol - leftCol) * metrics.cellW),
          height: Math.max(metrics.cellH, (visBot - visTop + 1) * metrics.cellH),
          nonce: sheenCounter++,
          tone,
        })
        return
      }
    }

    opts.onCopySheen({
      x: 8,
      y: 8,
      width: Math.max(40, hostRect.width - 16),
      height: Math.max(24, hostRect.height - 16),
      nonce: sheenCounter++,
      tone,
    })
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
    const resized = term.cols !== g.cols || term.rows !== g.rows
    if (resized) {
      cachedCellMetrics = null
      lastEmittedCursor = null
      term.resize(g.cols, g.rows)
    }
    const box = boxDims()
    host.classList.toggle('scroll', !!box && (g.cols > box.cols || g.rows > box.rows))
    // Defer cell metric measurement to the next animation frame (emitCursorMetric uses rAF)
    // so xterm has finished updating `.xterm-screen` dimensions after `term.resize()`.
    cachedCellMetrics = null
    emitCursorMetric(true)
    emitCopyBlockOverlay()
  }

  // Remote PTY resize is gated on owner status (focused pane claims 'take' ownership),
  // debounced so continuous drag/slider resizing does not flood backend RPCs while 0-RTT local reflow stays instant.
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
    if (key === geomAsked) return
    if (resizeDebounceTimer) clearTimeout(resizeDebounceTimer)
    resizeDebounceTimer = setTimeout(() => {
      resizeDebounceTimer = 0
      if (disposed || !focused || !s.writable) return
      const latestBox = boxDims()
      if (!latestBox || !far) return
      const latestKey = latestBox.cols + 'x' + latestBox.rows
      if (latestBox.cols === far.cols && latestBox.rows === far.rows) return
      if (geomBusy || latestKey === geomAsked) return
      geomAsked = latestKey
      geomBusy = true
      borrowed = true
      kPost('resize', {
        node_ip: s.node_ip,
        name: s.name,
        cols: latestBox.cols,
        rows: latestBox.rows,
        window: s.window,
      })
        .catch((e: Error) => {
          geomAsked = ''
          say('贴合失败（可滚动看全）：' + e.message)
        })
        .finally(() => {
          geomBusy = false
        })
    }, 120)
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

  function dispatchUserInputEvent() {
    if (typeof window === 'undefined') return
    const now = Date.now()
    if (now - lastUserInputEventAt < 400) return
    lastUserInputEventAt = now
    window.dispatchEvent(
      new CustomEvent('kore:term-user-input', {
        detail: { nodeIp: s.node_ip, name: s.name },
      }),
    )
  }

  function isProtocolReportOnly(data: string): boolean {
    if (data === '\x1b[I' || data === '\x1b[O') return true
    if (data.startsWith('\x1b[<') && data.endsWith('M')) {
      const m = data.slice(3, -1).match(/^(\d+);(\d+);(\d+)$/)
      if (m && (parseInt(m[1], 10) & 32) !== 0) return true
    }
    return false
  }

  function enqueueInputPayload(data: string) {
    markActed(s.node_ip + '/' + s.name)
    if (!isProtocolReportOnly(data)) {
      dispatchUserInputEvent()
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

  function input(data: string) {
    if (!focused || !s.writable || typeof data !== 'string' || !data) return
    if (copyMode.isActive()) return
    if (shouldDropDuplicateReport(data)) return

    // If user presses Esc while disconnected and keys are buffered, clear the offline buffer
    if (data === '\x1b' && !kws.connected() && inputQueue.length > 0) {
      clearInputQueue()
      return
    }

    if (ctrlArmed) {
      data = ctrlify(data)
      ctrlArmed = false
      onCtrl(false)
    }

    enqueueInputPayload(data)
  }

  // Insert text into a writable terminal even if a modal (e.g. PathBrowserDialog) temporarily borrowed focus.
  function insertText(data: string): boolean {
    if (disposed || !s.writable || typeof data !== 'string' || !data) return false
    if (copyMode.isActive()) copyMode.exit()
    enqueueInputPayload(data)
    return true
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
        reason: '无网络连接',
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
      emitWaiting({
        visible: true,
        mode: 'degraded',
        reason: '实时流无响应，正在切换抓屏…',
        detail: '本地历史可自由滚动，15s 后自动尝试恢复实时流',
        canRetry: true,
      })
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
          reason: '无网络连接',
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
          reason: isOffline ? '无网络连接' : reason || '断线重连中…',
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

    // 5. REX-42 seam: OSC 11 background color & OSC 111 reset for Fill-with-program-colors
    term.parser.registerOscHandler(11, (data) => {
      if (data === '?') return false
      const hex = parseOscColorToHex(data)
      if (hex) opts.onProgramBgChange?.(hex)
      return false
    })
    term.parser.registerOscHandler(111, () => {
      opts.onProgramBgChange?.(null)
      return false
    })
  }

  // --- mount ---
  term.open(host)
  syncViewportTransparency()

  // Track Shift key globally while pointer interacts with terminal for Shift-hold mouse bypass,
  // and always reset shiftHeld on window blur / visibility hide so Shift-hold never sticks.
  const onShiftKey = (ev: KeyboardEvent) => {
    shiftHeld = ev.shiftKey
  }
  const onWindowBlur = () => {
    shiftHeld = false
  }
  const onVisibilityChange = () => {
    if (document.hidden) shiftHeld = false
  }
  const onPointerDown = (ev: PointerEvent) => {
    shiftHeld = ev.shiftKey
    recordLastFocusedTerm(winId, ctl)
  }
  const onFocusIn = () => {
    recordLastFocusedTerm(winId, ctl)
  }
  window.addEventListener('keydown', onShiftKey, { passive: true })
  window.addEventListener('keyup', onShiftKey, { passive: true })
  window.addEventListener('blur', onWindowBlur)
  document.addEventListener('visibilitychange', onVisibilityChange)
  host.addEventListener('pointerdown', onPointerDown, { capture: true, passive: true })
  host.addEventListener('focusin', onFocusIn, { capture: true, passive: true })

  // Mobile touch scroll: single-finger vertical drags translate to scrollLines in normal buffer
  // so mobile users can smoothly scroll scrollback even while WaitingCover is active.
  // Skip scrollLines in alternate screen so TUI mouse/scroll apps work properly.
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
    if (term.buffer.active.type === 'alternate') return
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
    window.removeEventListener('blur', onWindowBlur)
    document.removeEventListener('visibilitychange', onVisibilityChange)
    host.removeEventListener('pointerdown', onPointerDown, { capture: true })
    host.removeEventListener('focusin', onFocusIn, { capture: true })
    host.removeEventListener('touchstart', onTouchStart)
    host.removeEventListener('touchmove', onTouchMove)
    host.removeEventListener('touchend', endTouch)
    host.removeEventListener('touchcancel', endTouch)
  }

  term.onData(input)
  const cursorDisp = term.onCursorMove(() => emitCursorMetric())
  const scrollDisp = term.onScroll(() => emitCursorMetric())
  const resizeDisp = term.onResize(() => {
    cachedCellMetrics = null
    lastEmittedCursor = null
    emitCursorMetric(true)
  })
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
      recordLastFocusedTerm(winId, ctl)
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
      emitCursorMetric(true)
    },
    blur() {
      focused = false
      term.options.disableStdin = true
      term.options.cursorBlink = false
      // REX-35: Do NOT discard buffered keystrokes on blur!
      emitCursorMetric(true)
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
      if (disposed || !s.writable || typeof data !== 'string' || !data) return
      if (copyMode.isActive()) return
      if (data === '\x1b' && !kws.connected() && inputQueue.length > 0) {
        clearInputQueue()
        return
      }
      if (ctrlArmed) {
        data = ctrlify(data)
        ctrlArmed = false
        onCtrl(false)
      }
      enqueueInputPayload(data)
    },
    insertText,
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
      if (retryEnableTimer) {
        clearTimeout(retryEnableTimer)
        retryEnableTimer = 0
      }
      emitWaiting({
        visible: true,
        mode: 'reconnecting',
        reason: '正在重新连接…',
        detail: '本地历史可自由滚动',
        canRetry: true,
      })
      // Unsubscribe cleanly BEFORE forcing WS reconnect so subscribe() doesn't churn unsub/sub
      unsub()
      kws.forceReconnect()
      subscribe(lastSeq > 0)
      retryEnableTimer = setTimeout(() => {
        retryEnableTimer = 0
        if (!disposed && !kws.connected() && wire !== 'screen') {
          emitWaiting({
            visible: true,
            mode: 'reconnecting',
            reason: '连接响应较慢，正在继续重试…',
            detail: '本地历史可自由滚动',
            canRetry: true,
          })
        }
      }, 2000)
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
      return computeCursorMetric(true)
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
      term.options.cursorWidth = Math.max(1, Math.round(cursorThicknessGet()))
      syncViewportTransparency()
      emitCursorMetric(true)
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
      if (resizeDebounceTimer) {
        clearTimeout(resizeDebounceTimer)
        resizeDebounceTimer = 0
      }
      if (retryEnableTimer) {
        clearTimeout(retryEnableTimer)
        retryEnableTimer = 0
      }
      unsubTheme()
      try {
        selDisp.dispose()
        cursorDisp.dispose()
        scrollDisp.dispose()
        resizeDisp.dispose()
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
