// Per-window terminal engine (Agent-Era Transport & Rendering):
// - Pooled HiDPI WebGL2 LRU (MAX_WEBGL_PANES = 4) with per-pane local fallback (never global poison)
//   + live DPR matchMedia & document.fonts.ready refit
// - Raw VT100 byte stream (`convertEol: false`) + per-instance TextDecoder (zero cross-pane CJK corruption)
// - DEC Mode 2026 (BSU/ESU) atomic frame coalescer + `xterm#5801` ED2 scroll-yank guard
// - CJK-safe Kitty Keyboard Protocol (`CSI u`) encoder (`xterm#6112` safe)
// - Native Unified WS v2 transport (`PROTOCOL_V2.md`): 12B `!BBHQ` binary wire, atomic
//   `KORESNP1` viewport-first snapshots (<1ms TTFF), true lazy `TERM_SCROLLBACK_REQ` pagination,
//   4-tier priority focus promotion (`kws.focusTerm`), and `term_pause`/`term_resume` flow control
// - Single authoritative debounced `own_block('take')` resize (unfocused panes preserve `far` cols
//   to eliminate Ink double-wrap corruption)
// - DECTCEM (`?25l`/`?25h`) cursor visibility tracking & native cursor suppression when custom overlay active
import { Terminal } from '@xterm/xterm'
import { FitAddon } from '@xterm/addon-fit'
import { WebglAddon } from '@xterm/addon-webgl'
import { Unicode11Addon } from '@xterm/addon-unicode11'
import { SearchAddon, type ISearchOptions } from '@xterm/addon-search'
import { WebLinksAddon } from '@xterm/addon-web-links'
import { kBlockInput, kBlockResize } from '@/lib/api'
import { copyText } from '@/lib/clipboard'
import { markActed } from '@/lib/seen'
import { getResolvedTheme, subscribeTheme } from '@/lib/theme'
import { kws } from './kws'
import {
  FTYPE_TERM_DATA,
  FTYPE_TERM_EVENT,
  FTYPE_TERM_RESIZE,
  FTYPE_TERM_RESUME_ACK,
  FTYPE_TERM_SCROLLBACK,
  FTYPE_TERM_VIEWPORT,
  MODE_ALT_SCREEN,
  MODE_APP_CURSOR_KEYS,
  MODE_AUTO_WRAP,
  MODE_BRACKETED_PASTE,
  MODE_CANONICAL_ECHO,
  MODE_CURSOR_VISIBLE,
  MODE_FOCUS_EVENTS,
  MODE_MOUSE_ANY,
  decodeUtf8Json,
  decodeViewportSnapshot,
  decodeViewportSnapshotSync,
  encodeUtf8,
  type ActivityRecord,
  type DecodedBinaryFrame,
  type ScrollbackChunk,
  type TermEventFrame,
  type TermResizeFrame,
  type TermResumeAck,
  type ViewportSnapshot,
} from './binary-wire'
import {
  copySheenGet,
  cursorBlinkGet,
  cursorRoundedGet,
  cursorShaderGet,
  cursorStyleGet,
  cursorThicknessGet,
  fontGet,
  fontSet,
  forceThemePaletteGet,
  lineHeightGet,
  minContrastGet,
  mouseModeGet,
  osc52ReadPolicyGet,
  osc52ReadPolicySet,
  osc52WritePolicyGet,
  osc52WritePolicySet,
  predictiveEchoGet,
  rendererGet,
  resolveTermFontFamily,
  scrollbackGet,
  subscribeTermSettings,
  themeIdGet,
  wantsWebgl,
  type CursorShaderMode,
  type CursorStyle,
} from './settings'
import { keybindingsStore } from '@/lib/keybindings'
import {
  relativeLuminance,
  remapAnsiToThemePalette,
  resolveXtermTheme,
  syncTermCssVarsFromTheme,
  type TerminalThemeMeta,
} from './themes'
export { syncTermCssVarsFromTheme }
import { VimCopyModeController, type CopyModeState } from './copy-mode'
import {
  KittyKeyboardController,
  SyncOutputCoalescer,
  isImeComposingEvent,
  writeWithScrollGuard,
  type SyncFrameMeta,
} from './sync-output'
import {
  applyMobileDisplayPresentation,
  clampMobileFontSize,
  getMobileDisplayModeSnapshot,
  getMobileKeyboardPrefsSnapshot,
  isCoarseTouchDevice,
  isMobileTerminalEnv,
  loadMobileDisplayMode,
  loadMobileKeyboardPrefs,
  saveMobileDisplayMode,
  saveMobileKeyboardPrefs,
  shouldClaimPtyOwnershipOnMobile,
  subscribeMobilePrefs,
  type MobileDisplayMode,
  type MobileKeyboardPrefs,
  type ModifierState,
  type TerminalMobileHandle,
  type TerminalMobileState,
} from './mobile-display'
import { TouchGestureController } from './touch-gestures'
import { MobileImeBridge, formatBracketedPastePayload } from './mobile-ime'
import { trackTelemetry } from '@/lib/telemetry'

const COLS_MIN = 20
const COLS_MAX = 400
const ROWS_MIN = 5
const ROWS_MAX = 200
const INPUT_BATCH_CODEPOINTS = 4096
const MAX_WS_INFLIGHT = 16
const HIDDEN_PAUSE_MS = 2_000
const PAUSED_BUFFER_MAX_BYTES = 1024 * 1024
const RESIZE_DEBOUNCE_MS = 120
const MAX_WEBGL_PANES = 4
const MAX_PROMPT_MARKS = 500
const LAZY_SB_CHUNK_SIZE = 250
const LAZY_SB_MAX_LINES = 2_000
const LAZY_SB_LIVE_CAP_BYTES = 512 * 1024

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

export interface DormantState {
  active: boolean
  provider?: string
  boundSessionId?: string
  cwd?: string
  reason?: string
  waking?: boolean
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
  cursorVisible: boolean
  thickness: number
  rounded: boolean
  shader: CursorShaderMode
  style: CursorStyle
  blink: boolean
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
  mobile?: boolean
  visible?: boolean
  onWaitingState?: (state: WaitingState | null) => void
  onDormantChange?: (state: DormantState | null) => void
  onRequestWake?: () => void
  onQueuedCount?: (chars: number) => void
  onCopyModeChange?: (state: CopyModeState) => void
  onCopyBlockOverlay?: (rect: CopyBlockOverlay | null) => void
  onProgramBgChange?: (bgHex: string | null) => void
  onActivityEvent?: (records: ActivityRecord[]) => void
  onOsc52Prompt?: (req: Osc52Request) => void
  onCursorChange?: (metric: CursorMetric) => void
  onCopySheen?: (rect: CopySheenRect) => void
  onSearchResults?: (results: { resultIndex: number; resultCount: number }) => void
  onPinchZoomBadge?: (fontPx: number | null) => void
}

export interface KoreTerminal {
  focus(domFocus?: boolean): void
  blur(): void
  fit(): void
  reload(): void
  setVisible(visible: boolean): void
  setMobile(mobile: boolean): void
  setWritable(writable: boolean): void
  setDormant?: (state: DormantState | null) => void
  setFont(px: number): void
  applyRenderer(): void
  applyMouseMode(): void
  applyTheme(): void
  applySettings(): void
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
  getMobileHandle(): TerminalMobileHandle
  dispose(): void
}

// Live terminals, so settings changes (font / renderer / mouse / theme / contrast / cursor)
// broadcast live to every mounted terminal pane, and Quick Look (⌘Y) can read xterm selections.
const registry = new Set<KoreTerminal>()
const webglModelResetters = new Set<() => void>()
let activeFocusedTerminal: KoreTerminal | null = null
let lastFocusedTerminalWinId: string | null = null

let sharedWebglSyncRaf = 0
function scheduleAllWebglModelResets(): void {
  if (sharedWebglSyncRaf) return
  sharedWebglSyncRaf = requestAnimationFrame(() => {
    sharedWebglSyncRaf = 0
    for (const resetModel of webglModelResetters) {
      try {
        resetModel()
      } catch {
        /* ignore */
      }
    }
  })
}

let fontsReadyHooked = false
function ensureFontsReadyHook(): void {
  if (fontsReadyHooked) return
  fontsReadyHooked = true
  if (typeof document === 'undefined' || !document.fonts?.ready) return
  // Only refresh once when webfonts actually transition from loading -> loaded.
  // Never fire per-pane on split when fonts are already loaded (which previously called
  // clearTextureAtlas() on @xterm/addon-webgl's shared TextureAtlas singleton and garbled sibling panes!).
  if (document.fonts.status === 'loaded') return
  void document.fonts.ready.then(() => {
    for (const ctl of registry) {
      try {
        ctl.fit()
      } catch {
        /* ignore */
      }
    }
    scheduleAllWebglModelResets()
  })
}

// WebGL2 LRU Pool (MAX_WEBGL_PANES = 4): prevents Chromium's 16-context limit exhaustion
// across multi-pane workbenches without ever poisoning global GPU rendering / backdrop-blur.
interface WebglPoolEntry {
  key: string
  isFocused: () => boolean
  isVisible: () => boolean
  release: () => void
  lastUsedAt: number
}

const webglPool = new Map<string, WebglPoolEntry>()
let webglPoolTick = 0

function webglPoolTouch(key: string): void {
  const entry = webglPool.get(key)
  if (entry) entry.lastUsedAt = ++webglPoolTick
}

function webglPoolRemove(key: string): void {
  webglPool.delete(key)
}

function webglPoolAcquire(entry: WebglPoolEntry): boolean {
  const existing = webglPool.get(entry.key)
  if (existing) {
    existing.lastUsedAt = ++webglPoolTick
    return true
  }
  while (webglPool.size >= MAX_WEBGL_PANES) {
    let victim: WebglPoolEntry | null = null
    for (const candidate of webglPool.values()) {
      if (candidate.key === entry.key) continue
      if (!victim) {
        victim = candidate
        continue
      }
      const candScore = (candidate.isVisible() ? 2 : 0) + (candidate.isFocused() ? 4 : 0)
      const vicScore = (victim.isVisible() ? 2 : 0) + (victim.isFocused() ? 4 : 0)
      if (
        candScore < vicScore ||
        (candScore === vicScore && candidate.lastUsedAt < victim.lastUsedAt)
      ) {
        victim = candidate
      }
    }
    if (!victim) return false
    webglPool.delete(victim.key)
    try {
      victim.release()
    } catch {
      /* ignore */
    }
  }
  entry.lastUsedAt = ++webglPoolTick
  webglPool.set(entry.key, entry)
  return true
}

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

export function sendToFocusedTerminal(data: string): boolean {
  if (!data || !activeFocusedTerminal) return false
  activeFocusedTerminal.send(data)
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

let broadcastingSettings = false

export function broadcastTerminalSettings() {
  if (broadcastingSettings) return
  broadcastingSettings = true
  try {
    syncTermCssVarsFromTheme(themeIdGet(), getResolvedTheme(), minContrastGet())
    for (const t of registry) {
      t.applySettings()
    }
  } finally {
    broadcastingSettings = false
  }
}

// Single reactive source of truth: any setter in `lib/term/settings.ts` automatically pushes live
// to every mounted terminal instance without needing any bridge adapter.
subscribeTermSettings(() => {
  broadcastTerminalSettings()
})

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

  // Alt+1..9 quick workspace switch (handled directly by App.tsx outside keybindingsStore)
  if (ev.altKey && !ev.metaKey && !ev.ctrlKey && !ev.shiftKey) {
    const key = (ev.key || '').toLowerCase()
    const code = ev.code || ''
    if (/^Digit[1-9]$/.test(code) || /^[1-9]$/.test(key)) return true
  }

  return keybindingsStore.wouldMatchEvent(ev, false)
}

interface PendingInput {
  clientSeq: number
  data: string
  inflight: boolean
  sentAt: number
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
    // One-shot local decoder (never share TextDecoder state across panes!)
    return new TextDecoder('utf-8', { fatal: false }).decode(u8)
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
  let stream: { kind: 'ws'; id: string; subId: number } | null = null
  let wire: '' | 'bytes' = ''
  let far: { cols: number; rows: number } | null = null
  let farSure = false
  let pendingGapReset = false
  let lastSeq = 0
  let modeBits = MODE_CURSOR_VISIBLE
  const activeMouseTrackingModes = new Set<number>()
  let pendingSnapshotScrollToBottom = false
  let cursorVisible = true
  let decckmActive = false
  let bracketedPasteActive = false
  let isWritable = !!s.writable
  let got = 0
  let downs = 0
  let errRetries = 0
  let attachStartedAt = 0
  let firstFrameLoggedGen = -1
  let retryTimer: ReturnType<typeof setTimeout> | 0 = 0
  let hiddenPauseTimer: ReturnType<typeof setTimeout> | 0 = 0
  let httpRetryTimer: ReturnType<typeof setTimeout> | 0 = 0
  let resizeDebounceTimer: ReturnType<typeof setTimeout> | 0 = 0
  let retryEnableTimer: ReturnType<typeof setTimeout> | 0 = 0
  let bracketedSubmitTimer: ReturnType<typeof setTimeout> | 0 = 0
  // P2-1: Honor initial `opts.visible` so hidden tabs NEVER mount WebGL2 or burn LRU slots on mount!
  let visible = opts.visible !== false
  let renderingPaused = !visible
  let pausedForHidden = false
  let pausedRenderChunks: Uint8Array[] = []
  let pausedRenderBytes = 0
  let lastUserInputEventAt = 0

  // Monotonic subscription generation & FIFO queue while async zlib KORESNP1 decode is pending
  let subGen = 0
  let inflightSnapshotGen: number | null = null
  let inflightSnapshotQueue: DecodedBinaryFrame[] = []

  // True lazy scrollback pagination state (`FTYPE_TERM_SCROLLBACK_REQ (0x07)` -> `0x06`)
  let lazySbGen = -1
  let lazySbNextBefore: number | null = null
  let lazySbBaseLine = 0
  let lazySbEpoch: number | undefined = undefined
  let lazySbFetchedLines = 0
  let lazySbCommittedPages = 0
  let lazySbPages: string[][] = []
  let lazySbInFlight = false
  let lazySbDone = true
  let lazySbTimer: ReturnType<typeof setTimeout> | 0 = 0
  let lazySbViewportSeq = ''
  let lazySbSnapCols = 0
  let lazySbSnapRows = 0
  let lazySbLiveChunks: Uint8Array[] = []
  let lazySbLiveBytes = 0

  // P0-4: Mutable mobile prop updated live via `engine.setMobile(nextMobile)`
  let mobileFlag: boolean | undefined = opts.mobile
  const isMobileActive = () => isMobileTerminalEnv(mobileFlag)
  let mobileDisplayMode: MobileDisplayMode = isMobileActive() ? loadMobileDisplayMode() : 'fit'
  let mobileSelectionMode = false
  let mobileKeyboardOpen = false
  let mobileKeyboardPrefs: MobileKeyboardPrefs = loadMobileKeyboardPrefs()
  const mobileSubscribers = new Set<(st: TerminalMobileState) => void>()

  // Per-instance UTF-8 stream decoder (isolates split multi-byte CJK sequences per pane!)
  let utf8Decoder = new TextDecoder('utf-8', { fatal: false })
  const kittyKeyboard = new KittyKeyboardController()
  let disposeKittyParser: (() => void) | null = null
  let imeBridge: MobileImeBridge | null = null
  let touchGestures: TouchGestureController | null = null

  let inputQueue: PendingInput[] = []
  let httpSending = false
  let predictedEchoCols = 0
  let geomAsked = ''
  let borrowed = false
  let focused = false
  let disposed = false
  let ctrlArmed = false
  let readyFired = false
  let activeThemeMeta: TerminalThemeMeta | null = null
  let resolvedCursorColor = '#ffcb6b'
  let osc52ReqCounter = 1
  let sheenCounter = 1

  // REX-38: OSC 133 prompt line marks
  const promptMarks: number[] = []
  // REX-41: Focus & mouse motion deduplication state
  let lastFocusSent: boolean | null = null
  let lastMouseMotionKey = ''
  let shiftHeld = false

  // Immortal dormant session state (non-destructive: preserved scrollback stays scrollable)
  let dormantState: DormantState | null = null

  const emitWaiting = (state: WaitingState | null) => {
    // While dormant, never raise a WaitingCover (connecting/reconnecting/offline/degraded):
    // the preserved scrollback stays fully visible and the dormant divider banner carries state.
    if (state && dormantState?.active) return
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

  const applyDormantState = (next: DormantState | null) => {
    const normalized = next && next.active !== false ? { ...next, active: true } : null
    if (normalized === null) {
      if (dormantState === null) return
      dormantState = null
      try {
        opts.onDormantChange?.(null)
      } catch {
        /* ignore */
      }
      return
    }
    dormantState = normalized
    // Never let a WaitingCover / Connecting overlay obscure preserved scrollback while dormant.
    emitWaiting(null)
    markReady()
    try {
      opts.onDormantChange?.(dormantState)
    } catch {
      /* ignore */
    }
  }

  function hasCustomPersistentCursor(): boolean {
    return cursorThicknessGet() !== 2 || cursorRoundedGet()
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
    resolvedCursorColor =
      (typeof xtermTheme.cursor === 'string' && xtermTheme.cursor) || '#ffcb6b'
    const useCustomOverlay = hasCustomPersistentCursor()
    host.dataset.customCursor = useCustomOverlay ? 'true' : 'false'
    syncTermCssVarsFromTheme(tid, resolvedMode, contrast)
    if (useCustomOverlay) {
      // Hide xterm's native cursor cleanly in BOTH WebGL2 and DOM renderers so
      // CursorShaderOverlay renders a single crisp cursor with zero double-cursor ghosting.
      return {
        ...xtermTheme,
        cursor: 'transparent',
        cursorAccent: 'transparent',
      }
    }
    return xtermTheme
  }

  const term = new Terminal({
    allowProposedApi: true,
    convertEol: false,
    rescaleOverlappingGlyphs: true,
    cursorBlink: false,
    cursorStyle: cursorStyleGet(),
    cursorWidth: Math.max(1, Math.round(cursorThicknessGet())),
    cursorInactiveStyle: 'outline',
    disableStdin: true,
    scrollback: scrollbackGet(),
    fontSize: fontGet(),
    fontFamily: resolveTermFontFamily(),
    lineHeight: lineHeightGet(),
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

  // Bidirectional live sync when mobile display mode or keyboard prefs are updated from Settings
  const unsubMobilePrefs = subscribeMobilePrefs(() => {
    if (disposed) return
    let dirty = false
    const nextPrefs = getMobileKeyboardPrefsSnapshot()
    if (
      nextPrefs.openKeyboardManually !== mobileKeyboardPrefs.openKeyboardManually ||
      nextPrefs.autocorrect !== mobileKeyboardPrefs.autocorrect ||
      nextPrefs.keepKeyboardOpen !== mobileKeyboardPrefs.keepKeyboardOpen
    ) {
      mobileKeyboardPrefs = { ...nextPrefs }
      imeBridge?.applyAttributes()
      dirty = true
    }
    if (isMobileActive()) {
      const nextMode = getMobileDisplayModeSnapshot()
      if (nextMode !== mobileDisplayMode) {
        const wasFit = mobileDisplayMode === 'fit'
        mobileDisplayMode = nextMode
        if (wasFit && nextMode !== 'fit' && borrowed) {
          release()
        }
        setGeom(localGeom())
        if (nextMode === 'fit') fitGeom()
        ensureCursorInHostView(true)
        dirty = true
      }
    }
    if (dirty) notifyMobileState()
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
    const xtermEl = host.querySelector('.xterm') as HTMLElement | null
    const isTransformed = Boolean(
      xtermEl && xtermEl.style.transform && xtermEl.style.transform !== 'none',
    )
    const cssCell = (term as any)._core?._renderService?.dimensions?.css?.cell as
      | { width?: number; height?: number }
      | undefined
    // P2-2: When `.xterm` has a CSS scale transform (mobile `zoom` / scaled `pan`),
    // derive exact visual cell dimensions from `screenRect.width / cols` and `screenRect.height / rows`.
    const cellW =
      !isTransformed && cssCell && typeof cssCell.width === 'number' && cssCell.width > 0
        ? cssCell.width
        : screenRect.width / term.cols
    const cellH =
      !isTransformed && cssCell && typeof cssCell.height === 'number' && cssCell.height > 0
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
    const color = resolvedCursorColor || '#ffcb6b'
    return {
      x,
      y,
      width: metrics.cellW,
      height: metrics.cellH,
      color,
      visible: readyFired && inViewport && focused && cursorVisible && !copyMode.isActive(),
      cursorVisible,
      thickness: cursorThicknessGet(),
      rounded: cursorRoundedGet(),
      shader: cursorShaderGet(),
      style: cursorStyleGet(),
      blink: isWritable && cursorBlinkGet(),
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
        prev.cursorVisible === m.cursorVisible &&
        prev.color === m.color &&
        prev.thickness === m.thickness &&
        prev.rounded === m.rounded &&
        prev.shader === m.shader &&
        prev.style === m.style &&
        prev.blink === m.blink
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

  let mobileStateSnapshot: TerminalMobileState | null = null

  function getMobileState(): TerminalMobileState {
    const fontSize = term.options.fontSize ?? fontGet()
    const remoteCols = far?.cols ?? term.cols
    const remoteRows = far?.rows ?? term.rows
    const altScreen =
      term.buffer.active.type === 'alternate' || (modeBits & MODE_ALT_SCREEN) !== 0
    const modifiers = imeBridge
      ? imeBridge.getModifiers()
      : { ctrl: (ctrlArmed ? 'armed' : 'off') as ModifierState, alt: 'off' as ModifierState }
    const directKeyboardActive = imeBridge ? imeBridge.isDirectKeyboardActive() : false
    const prev = mobileStateSnapshot
    if (
      prev &&
      prev.displayMode === mobileDisplayMode &&
      prev.selectionMode === mobileSelectionMode &&
      prev.fontSize === fontSize &&
      prev.remoteCols === remoteCols &&
      prev.remoteRows === remoteRows &&
      prev.altScreen === altScreen &&
      prev.bracketedPaste === bracketedPasteActive &&
      prev.keyboardPrefs.openKeyboardManually === mobileKeyboardPrefs.openKeyboardManually &&
      prev.keyboardPrefs.autocorrect === mobileKeyboardPrefs.autocorrect &&
      prev.keyboardPrefs.keepKeyboardOpen === mobileKeyboardPrefs.keepKeyboardOpen &&
      prev.modifiers.ctrl === modifiers.ctrl &&
      prev.modifiers.alt === modifiers.alt &&
      prev.directKeyboardActive === directKeyboardActive
    ) {
      return prev
    }
    mobileStateSnapshot = {
      displayMode: mobileDisplayMode,
      selectionMode: mobileSelectionMode,
      fontSize,
      remoteCols,
      remoteRows,
      altScreen,
      bracketedPaste: bracketedPasteActive,
      keyboardPrefs: { ...mobileKeyboardPrefs },
      modifiers,
      directKeyboardActive,
    }
    return mobileStateSnapshot
  }

  function notifyMobileState() {
    if (disposed) return
    const prev = mobileStateSnapshot
    const next = getMobileState()
    if (next === prev || mobileSubscribers.size === 0) return
    for (const fn of mobileSubscribers) {
      try {
        fn(next)
      } catch {
        /* ignore subscriber throw */
      }
    }
  }

  function applyMobilePresentation() {
    applyMobileDisplayPresentation(host, mobileDisplayMode, {
      active: isMobileActive(),
    })
  }

  // P0-2: Keep active cursor row visible inside `host` whenever vertical overflow is active
  // (e.g. mobile `pan` mode with 50-row desktop session or `fit`+keyboard frozen-rows mode).
  let ensureCursorRaf = 0
  function ensureCursorInHostView(force = false) {
    if (disposed || !isMobileActive() || mobileSelectionMode) return
    const run = () => {
      ensureCursorRaf = 0
      if (disposed || !isMobileActive() || mobileSelectionMode) return
      const maxTop = host.scrollHeight - host.clientHeight
      if (maxTop <= 2) return
      const buf = term.buffer.active
      // Never yank user back to bottom if they intentionally scrolled up in normal scrollback
      if (!force && buf.type === 'normal' && buf.viewportY < buf.baseY) return
      const metrics = refreshCellMetrics()
      if (!metrics) return
      const relY = buf.baseY + buf.cursorY - buf.viewportY
      if (relY < 0 || relY >= term.rows) return
      const cursorTop = host.scrollTop + metrics.offsetY + relY * metrics.cellH
      const cursorBottom = cursorTop + metrics.cellH
      const pad = Math.max(8, Math.round(metrics.cellH * 0.5))
      if (cursorBottom + pad > host.scrollTop + host.clientHeight) {
        host.scrollTop = Math.min(maxTop, cursorBottom + pad - host.clientHeight)
      } else if (cursorTop - pad < host.scrollTop) {
        host.scrollTop = Math.max(0, cursorTop - pad)
      }
    }
    if (force) {
      run()
      if (!ensureCursorRaf) {
        ensureCursorRaf = requestAnimationFrame(run)
      }
    } else if (!ensureCursorRaf) {
      ensureCursorRaf = requestAnimationFrame(run)
    }
  }

  const isOwnerCandidate = () => {
    if (s.pane != null || !isWritable || !visible) return false
    if (typeof document !== 'undefined' && document.hidden) return false
    if (isMobileActive()) {
      // On mobile/touch, REX `openKeyboardManually: true` keeps `.xterm-helper-textarea`
      // unfocused until explicitly summoned; allow explicit `fit` mode (`重排至手机`) on a
      // visible pane to claim ownership while still honoring the Dual Keyboard-Geometry Rule.
      if (!focused && mobileDisplayMode !== 'fit') return false
      return shouldClaimPtyOwnershipOnMobile({
        mobileActive: true,
        displayMode: mobileDisplayMode,
        keyboardOpen: mobileKeyboardOpen,
        altScreen:
          term.buffer.active.type === 'alternate' || (modeBits & MODE_ALT_SCREEN) !== 0,
      })
    }
    return focused
  }

  // Authoritative geometry rule:
  // - Desktop focused owner fits its browser tile (`boxDims()`).
  // - Mobile in `'pan'` / `'zoom'` stays Passive Desktop Mirror (`far` cols/rows, ZERO `own_block`!).
  // - Mobile in `'fit'` while keyboard is open in Normal Screen freezes current rows (REX Dual Rule).
  // - Unfocused / read-only panes preserve `far` (`far.cols x far.rows`) so remote TUIs
  //   (Claude Code / Codex / AGY / Ink) NEVER double-wrap or break relative `\x1b[nA` redraws!
  const localGeom = () => {
    if (
      isMobileActive() &&
      mobileDisplayMode === 'fit' &&
      mobileKeyboardOpen &&
      term.buffer.active.type !== 'alternate' &&
      term.cols >= COLS_MIN &&
      term.rows >= ROWS_MIN
    ) {
      return { cols: term.cols, rows: term.rows }
    }
    if (isOwnerCandidate()) return boxDims() || (farSure && far ? far : null)
    if (farSure && far) return far
    return boxDims()
  }

  function setGeom(g: { cols: number; rows: number } | null) {
    if (!g) return
    const resized = term.cols !== g.cols || term.rows !== g.rows
    if (resized) {
      cachedCellMetrics = null
      lastEmittedCursor = null
      term.resize(g.cols, g.rows)
    }
    if (isMobileActive()) {
      applyMobilePresentation()
      if (resized || mobileKeyboardOpen) {
        ensureCursorInHostView(false)
      }
    } else {
      applyMobileDisplayPresentation(host, 'fit', { active: false })
      const box = boxDims()
      const wantScroll = !!box && (g.cols > box.cols || g.rows > box.rows)
      if (wantScroll !== host.classList.contains('scroll')) {
        host.classList.toggle('scroll', wantScroll)
      }
    }
    // Defer cell metric measurement to the next animation frame (emitCursorMetric uses rAF)
    // so xterm has finished updating `.xterm-screen` dimensions after `term.resize()`.
    cachedCellMetrics = null
    emitCursorMetric(true)
    emitCopyBlockOverlay()
  }

  // Single authoritative resize path (`own_block('take')` over WS v2, fallback `POST /api/v2/blocks/resize`):
  // - Unfocused / non-owner panes stay locked to `far` cols/rows.
  // - Focused owner sends ONE debounced (120ms) `own_block('take', { cols, rows, pixel_w, pixel_h })`
  //   ONLY when `cols`/`rows` actually changed from `far`.
  function fitGeom() {
    if (s.pane != null || disposed) return
    const box = boxDims()
    setGeom(localGeom())
    if (!isOwnerCandidate() || !box) {
      if (resizeDebounceTimer) {
        clearTimeout(resizeDebounceTimer)
        resizeDebounceTimer = 0
      }
      return
    }

    if (far && box.cols === far.cols && box.rows === far.rows) {
      geomAsked = ''
      if (resizeDebounceTimer) {
        clearTimeout(resizeDebounceTimer)
        resizeDebounceTimer = 0
      }
      return
    }

    const key = box.cols + 'x' + box.rows
    if (key === geomAsked) return
    if (resizeDebounceTimer) clearTimeout(resizeDebounceTimer)
    resizeDebounceTimer = setTimeout(() => {
      resizeDebounceTimer = 0
      if (disposed || !isOwnerCandidate()) return
      const latestBox = boxDims()
      if (!latestBox) return
      if (far && latestBox.cols === far.cols && latestBox.rows === far.rows) {
        geomAsked = ''
        return
      }
      const latestKey = latestBox.cols + 'x' + latestBox.rows
      if (latestKey === geomAsked) return
      geomAsked = latestKey
      borrowed = true
      const activeSubId = stream?.subId || kws.subNumFor(id)
      const sentWs =
        activeSubId > 0
          ? kws.sendTermResize(activeSubId, {
              cols: latestBox.cols,
              rows: latestBox.rows,
              pixel_w: Math.round(host.clientWidth),
              pixel_h: Math.round(host.clientHeight),
              lease: 'take',
            })
          : false
      trackTelemetry('term_resize', {
        session: s.name,
        via: sentWs ? 'ws' : 'http',
        cols: latestBox.cols,
        rows: latestBox.rows,
        far_cols: far?.cols ?? 0,
        far_rows: far?.rows ?? 0,
        mobile_mode: mobileDisplayMode,
        host_w: Math.round(host.clientWidth),
        host_h: Math.round(host.clientHeight),
      })
      if (!sentWs) {
        void kBlockResize({
          node_ip: s.node_ip,
          name: s.name,
          cols: latestBox.cols,
          rows: latestBox.rows,
          pixel_w: Math.round(host.clientWidth),
          pixel_h: Math.round(host.clientHeight),
          window: s.window,
          pane: s.pane,
        })
          .then((d) => {
            if (disposed) return
            if (!d?.ok) {
              if (geomAsked === latestKey) geomAsked = ''
              return
            }
            const gotCols = Number(d.size?.cols ?? d.cols) || latestBox.cols
            const gotRows = Number(d.size?.rows ?? d.rows) || latestBox.rows
            far = { cols: Math.max(2, gotCols), rows: Math.max(2, gotRows) }
            farSure = true
            setGeom(localGeom())
            notifyMobileState()
          })
          .catch(() => {
            if (geomAsked === latestKey) geomAsked = ''
          })
      }
    }, RESIZE_DEBOUNCE_MS)
  }

  function release() {
    if (resizeDebounceTimer) {
      clearTimeout(resizeDebounceTimer)
      resizeDebounceTimer = 0
    }
    geomAsked = ''
    if (borrowed) {
      borrowed = false
      const activeSubId = stream?.subId || kws.subNumFor(id)
      const sentWs =
        activeSubId > 0
          ? kws.sendTermResize(activeSubId, {
              cols: Math.max(COLS_MIN, term.cols),
              rows: Math.max(ROWS_MIN, term.rows),
              lease: 'disown',
            })
          : false
      if (!sentWs) {
        void kBlockResize({
          node_ip: s.node_ip,
          name: s.name,
          cols: Math.max(COLS_MIN, term.cols),
          rows: Math.max(ROWS_MIN, term.rows),
          auto: true,
          window: s.window,
          pane: s.pane,
        }).catch(() => {})
      }
    }
  }

  function reconcilePredictedEcho() {
    if (predictedEchoCols <= 0) return
    const eraseCols = Math.min(predictedEchoCols, term.buffer.active.cursorX)
    if (eraseCols > 0) {
      term.write('\b \b'.repeat(eraseCols))
    }
    predictedEchoCols = 0
  }

  function flushCoalescedFrame(frameBytes: Uint8Array, meta: SyncFrameMeta) {
    if (disposed || frameBytes.byteLength === 0) return
    reconcilePredictedEcho()
    const onDone = () => {
      emitCursorMetric()
      if (isMobileActive()) ensureCursorInHostView(false)
    }
    if (forceThemePaletteGet() && activeThemeMeta) {
      const str = utf8Decoder.decode(frameBytes, { stream: true })
      writeWithScrollGuard(
        term,
        remapAnsiToThemePalette(str, activeThemeMeta),
        meta.hasEd2,
        onDone,
      )
    } else {
      writeWithScrollGuard(term, frameBytes, meta.hasEd2, onDone)
    }
  }

  const syncOutput = new SyncOutputCoalescer(flushCoalescedFrame)

  function cancelLazyScrollback() {
    if (lazySbTimer) {
      clearTimeout(lazySbTimer)
      lazySbTimer = 0
    }
    lazySbGen = -1
    lazySbNextBefore = null
    lazySbFetchedLines = 0
    lazySbCommittedPages = 0
    lazySbPages = []
    lazySbInFlight = false
    lazySbDone = true
    lazySbViewportSeq = ''
    lazySbSnapCols = 0
    lazySbSnapRows = 0
    lazySbLiveChunks = []
    lazySbLiveBytes = 0
  }

  function resetTerminalState() {
    cancelLazyScrollback()
    syncOutput.reset()
    pausedRenderChunks = []
    pausedRenderBytes = 0
    pendingSnapshotScrollToBottom = false
    kittyKeyboard.reset()
    utf8Decoder = new TextDecoder('utf-8', { fatal: false })
    predictedEchoCols = 0
    cursorVisible = true
    decckmActive = false
    bracketedPasteActive = false
    activeMouseTrackingModes.clear()
    modeBits |= MODE_CURSOR_VISIBLE
    modeBits &= ~(MODE_BRACKETED_PASTE | MODE_MOUSE_ANY)
    term.reset()
    emitCursorMetric(true)
    notifyMobileState()
  }

  function feedPtyBytes(data: Uint8Array) {
    if (disposed || data.byteLength === 0) return
    if (renderingPaused) {
      const copy = data.slice()
      pausedRenderChunks.push(copy)
      pausedRenderBytes += copy.byteLength
      // Keep hidden buffer bounded if bytes arrive before server processes `term_pause`
      while (pausedRenderBytes > PAUSED_BUFFER_MAX_BYTES && pausedRenderChunks.length > 1) {
        const oldest = pausedRenderChunks.shift()!
        pausedRenderBytes -= oldest.byteLength
        syncOutput.feed(oldest)
      }
      return
    }
    syncOutput.feed(data)
  }

  function flushPausedRenderBuffer() {
    if (pausedRenderChunks.length === 0) return
    const chunks = pausedRenderChunks
    pausedRenderChunks = []
    pausedRenderBytes = 0
    for (const chunk of chunks) {
      syncOutput.feed(chunk)
    }
  }

  function buildAtomicViewportRestore(snap: ViewportSnapshot): string {
    const cols = Math.max(2, snap.size.cols | 0)
    const rows = Math.max(2, snap.size.rows | 0)
    const cx = Math.max(0, Math.min(cols - 1, snap.cursor.x | 0))
    const cy = Math.max(0, Math.min(rows - 1, snap.cursor.y | 0))
    const inAlt = (snap.mode_bits & MODE_ALT_SCREEN) !== 0
    const curVis = snap.cursor.visible || (snap.mode_bits & MODE_CURSOR_VISIBLE) !== 0
    const autoWrap = (snap.mode_bits & MODE_AUTO_WRAP) !== 0 || snap.mode_bits === 0
    const bracketed = (snap.mode_bits & MODE_BRACKETED_PASTE) !== 0
    const appCursor = (snap.mode_bits & MODE_APP_CURSOR_KEYS) !== 0
    const focusEv = (snap.mode_bits & MODE_FOCUS_EVENTS) !== 0

    let vp = ''
    if (inAlt) {
      vp += '\x1b[?1049h'
    }
    vp += '\x1b[0m\x1b[2J\x1b[H'
    vp += snap.viewport_ansi || ''
    vp += '\x1b[0m'
    if (snap.restore_ansi) {
      vp += snap.restore_ansi
    }
    vp += autoWrap ? '\x1b[?7h' : '\x1b[?7l'
    if (bracketed) vp += '\x1b[?2004h'
    if (appCursor) vp += '\x1b[?1h'
    if (focusEv) vp += '\x1b[?1004h'
    vp += `\x1b[${cy + 1};${cx + 1}H`
    vp += curVis ? '\x1b[?25h' : '\x1b[?25l'
    return vp
  }

  function requestNextScrollbackPage(expectedGen: number) {
    if (disposed || subGen !== expectedGen || lazySbGen !== expectedGen) return
    if (lazySbDone || lazySbInFlight) return
    if ((modeBits & MODE_ALT_SCREEN) !== 0 || term.buffer.active.type === 'alternate') {
      cancelLazyScrollback()
      return
    }
    const remaining = LAZY_SB_MAX_LINES - lazySbFetchedLines
    if (remaining <= 0) {
      lazySbDone = true
      lazySbLiveChunks = []
      lazySbLiveBytes = 0
      lazySbPages = []
      return
    }
    const activeSubId = stream?.subId || kws.subNumFor(id)
    if (!activeSubId || !kws.connected()) {
      cancelLazyScrollback()
      return
    }
    const count = Math.min(LAZY_SB_CHUNK_SIZE, remaining)
    lazySbInFlight = true
    const sent = kws.requestScrollback(activeSubId, lazySbNextBefore, count, lazySbEpoch)
    if (!sent) {
      cancelLazyScrollback()
    }
  }

  function rehydrateLazyScrollback(expectedGen: number) {
    if (disposed || subGen !== expectedGen || lazySbGen !== expectedGen) return
    if ((modeBits & MODE_ALT_SCREEN) !== 0 || term.buffer.active.type === 'alternate') {
      cancelLazyScrollback()
      return
    }
    if (lazySbPages.length === 0 || !lazySbViewportSeq) return
    // If remote resized cols/rows after live output arrived, abort scrollback rewrite so live layout stays pristine
    if (lazySbLiveChunks.length > 0 && (term.cols !== lazySbSnapCols || term.rows !== lazySbSnapRows)) {
      cancelLazyScrollback()
      return
    }

    // Flatten collected pages in oldest -> newest order
    const allLines: string[] = []
    for (const page of lazySbPages) {
      for (const ln of page) allLines.push(ln)
    }
    if (allLines.length === 0) return

    const buf = term.buffer.active
    const wasAtBottom = buf.viewportY >= buf.baseY
    const distFromBottom = Math.max(0, buf.baseY - buf.viewportY)

    // Atomic single-write rehydration:
    // 1. Clear scrollback (ED3) + viewport (ED2) without full term.reset()
    // 2. Write collected scrollback lines + exactly `term.rows` CRLFs to push 100% into xterm scrollback (0 blank lines!)
    // 3. Paint saved atomic viewport restore + replay any live bytes received since snap.seq
    const sbPrefix = '\x1b[?25l\x1b[0m\x1b[r\x1b[?6l\x1b[?7l\x1b[?1049l\x1b[2J\x1b[3J\x1b[H'
    const pushCrlfs = '\x1b[0m' + '\r\n'.repeat(Math.max(1, term.rows))
    const headBytes = encodeUtf8(sbPrefix + allLines.join('\r\n') + pushCrlfs + lazySbViewportSeq)

    let totalLen = headBytes.byteLength
    for (const c of lazySbLiveChunks) totalLen += c.byteLength
    const combined = new Uint8Array(totalLen)
    combined.set(headBytes, 0)
    let off = headBytes.byteLength
    for (const c of lazySbLiveChunks) {
      combined.set(c, off)
      off += c.byteLength
    }

    syncOutput.flush()
    lazySbCommittedPages = lazySbPages.length

    const payload: Uint8Array | string =
      forceThemePaletteGet() && activeThemeMeta
        ? remapAnsiToThemePalette(new TextDecoder('utf-8', { fatal: false }).decode(combined), activeThemeMeta)
        : combined

    term.write(payload, () => {
      if (disposed || subGen !== expectedGen) return
      const b = term.buffer.active
      if (wasAtBottom) {
        term.scrollToBottom()
      } else {
        term.scrollToLine(Math.max(0, b.baseY - distFromBottom))
      }
      emitCursorMetric(true)
    })
  }

  function handleScrollbackChunk(chunk: ScrollbackChunk | null) {
    if (disposed || lazySbGen !== subGen || lazySbDone) return
    lazySbInFlight = false
    const expectedGen = subGen
    if (!chunk || !Array.isArray(chunk.lines) || chunk.lines.length === 0) {
      if (lazySbPages.length > lazySbCommittedPages) {
        rehydrateLazyScrollback(expectedGen)
      }
      lazySbDone = true
      lazySbLiveChunks = []
      lazySbLiveBytes = 0
      lazySbPages = []
      return
    }
    if (
      typeof chunk.epoch === 'number' &&
      chunk.epoch > 0 &&
      typeof lazySbEpoch === 'number' &&
      lazySbEpoch > 0 &&
      chunk.epoch !== lazySbEpoch
    ) {
      // Daemon scrollback epoch rotated mid-pagination: discard stale pages cleanly
      cancelLazyScrollback()
      return
    }
    if (typeof chunk.base_line === 'number' && chunk.base_line >= 0) {
      lazySbBaseLine = chunk.base_line
    }

    // Chunks walk backward toward base_line -> unshift to maintain oldest-first ordering
    lazySbPages.unshift(chunk.lines)
    lazySbFetchedLines += chunk.lines.length
    lazySbNextBefore = chunk.start_line

    const hasMore = chunk.start_line > lazySbBaseLine && lazySbFetchedLines < LAZY_SB_MAX_LINES

    // Commit immediately on first page (recent 250 lines available in ~10ms) and on final page
    if (lazySbCommittedPages === 0 || !hasMore) {
      rehydrateLazyScrollback(expectedGen)
    }

    if (hasMore) {
      if (lazySbTimer) clearTimeout(lazySbTimer)
      lazySbTimer = setTimeout(() => {
        lazySbTimer = 0
        requestNextScrollbackPage(expectedGen)
      }, 8)
    } else {
      lazySbDone = true
      lazySbLiveChunks = []
      lazySbLiveBytes = 0
      lazySbPages = []
    }
  }

  function applyViewportSnapshot(snap: ViewportSnapshot, frameSeq: number) {
    if (disposed) return
    const myGen = subGen
    cancelLazyScrollback()

    const cols = Math.max(2, snap.size.cols | 0)
    const rows = Math.max(2, snap.size.rows | 0)
    const inAlt = (snap.mode_bits & MODE_ALT_SCREEN) !== 0
    const curVis = snap.cursor.visible || (snap.mode_bits & MODE_CURSOR_VISIBLE) !== 0
    const bracketed = (snap.mode_bits & MODE_BRACKETED_PASTE) !== 0
    const appCursor = (snap.mode_bits & MODE_APP_CURSOR_KEYS) !== 0

    far = { cols, rows }
    farSure = true
    geomAsked = ''
    cursorVisible = curVis
    bracketedPasteActive = bracketed
    decckmActive = appCursor
    if ((snap.mode_bits & MODE_MOUSE_ANY) === 0) {
      activeMouseTrackingModes.clear()
    }

    const isAltOrMouse = (snap.mode_bits & (MODE_ALT_SCREEN | MODE_MOUSE_ANY)) !== 0
    if (isAltOrMouse) {
      modeBits = snap.mode_bits & ~MODE_CANONICAL_ECHO
      predictedEchoCols = 0
    } else {
      modeBits = snap.mode_bits
    }

    const effectiveSeq = Math.max(frameSeq, snap.seq || 0)
    const shouldReset = pendingGapReset || (!got && lastSeq === 0)
    if (effectiveSeq > lastSeq) lastSeq = effectiveSeq
    if (shouldReset) {
      pendingGapReset = false
      resetTerminalState()
      cursorVisible = curVis
      bracketedPasteActive = bracketed
      decckmActive = appCursor
      modeBits = isAltOrMouse ? snap.mode_bits & ~MODE_CANONICAL_ECHO : snap.mode_bits
    }

    // Paint viewport at exact authored `far` dimensions BEFORE claiming local owner resize
    setGeom(far)

    const vpRestore = buildAtomicViewportRestore(snap)
    const vpBytes = encodeUtf8(vpRestore)

    // If checkpoint snapshot already carries inline scrollback_ansi, push it cleanly before viewport
    if (!inAlt && snap.scrollback_ansi && snap.scrollback_ansi.length > 0) {
      const sbBytes = encodeUtf8(snap.scrollback_ansi)
      const needsTrailingCrlf = sbBytes[sbBytes.byteLength - 1] !== 0x0a
      const pushCount = Math.max(0, term.rows - 1) + (needsTrailingCrlf ? 1 : 0)
      feedPtyBytes(
        encodeUtf8('\x1b[?25l\x1b[0m\x1b[r\x1b[?6l\x1b[?7l\x1b[?1049l\x1b[2J\x1b[3J\x1b[H'),
      )
      feedPtyBytes(sbBytes)
      feedPtyBytes(encodeUtf8('\x1b[0m' + '\r\n'.repeat(pushCount)))
      got += sbBytes.byteLength
    }

    feedPtyBytes(vpBytes)
    got += vpBytes.byteLength

    if (renderingPaused) {
      if (shouldReset && (snap.scrollback_lines > 0 || snap.scrollback_ansi.length > 0)) {
        pendingSnapshotScrollToBottom = true
      }
      markReady()
      notifyMobileState()
      return
    }

    syncOutput.flush()
    // Write-completion barrier: first paint finishes in <1ms, then kick off lazy scrollback pagination
    term.write('', () => {
      if (disposed || subGen !== myGen) return
      if (shouldReset) {
        term.scrollToBottom()
      }
      markReady()
      fitGeom()
      emitCursorMetric(true)
      notifyMobileState()

      // True lazy scrollback pagination (250-line chunks walking back to base_line, capped at 2,000 lines)
      if (!inAlt && snap.scrollback_lines > 0 && !snap.scrollback_ansi) {
        lazySbGen = myGen
        lazySbBaseLine = typeof snap.scrollback_base_line === 'number' ? Math.max(0, snap.scrollback_base_line) : 0
        lazySbEpoch = typeof snap.scrollback_epoch === 'number' && snap.scrollback_epoch > 0 ? snap.scrollback_epoch : undefined
        lazySbNextBefore =
          lazySbEpoch !== undefined
            ? lazySbBaseLine + snap.scrollback_lines
            : null
        lazySbFetchedLines = 0
        lazySbCommittedPages = 0
        lazySbPages = []
        lazySbInFlight = false
        lazySbDone = false
        lazySbViewportSeq = vpRestore
        lazySbSnapCols = cols
        lazySbSnapRows = rows
        lazySbLiveChunks = []
        lazySbLiveBytes = 0
        lazySbTimer = setTimeout(() => {
          lazySbTimer = 0
          requestNextScrollbackPage(myGen)
        }, 16)
      }
    })
  }

  function canonicalPredictiveEchoCols(data: string): number {
    if (!predictiveEchoGet()) return 0
    if (wire !== 'bytes') return 0
    if (term.buffer.active.type !== 'normal') return 0
    if ((modeBits & MODE_ALT_SCREEN) !== 0) return 0
    if ((modeBits & MODE_MOUSE_ANY) !== 0) return 0
    if ((modeBits & MODE_CANONICAL_ECHO) === 0) return 0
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
    // Shift-hold or Mobile Selection Mode mouse bypass: suppress any xterm mouse escape report
    if ((shiftHeld || mobileSelectionMode) && (data.startsWith('\x1b[<') || data.startsWith('\x1b[M'))) {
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
    // Defense in depth: a dormant session must never send bytes into the dead PTY.
    if (dormantState?.active) return
    markActed(s.node_ip + '/' + s.name)
    if (!isProtocolReportOnly(data)) {
      dispatchUserInputEvent()
    }

    const predCols = canonicalPredictiveEchoCols(data)
    if (predCols > 0) {
      term.write(data)
      predictedEchoCols += predCols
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
    if (!focused || !isWritable || typeof data !== 'string' || !data) return
    if (copyMode.isActive()) return
    if (dormantState?.active) {
      // Never queue stray input into a dormant PTY; bare Enter (e.g. mobile IME) wakes instead.
      if (data === '\r') opts.onRequestWake?.()
      return
    }
    if (shouldDropDuplicateReport(data)) return
    if (imeBridge?.shouldSuppressDuplicateData(data)) return

    // If user presses Esc while disconnected and keys are buffered, clear the offline buffer
    if (data === '\x1b' && !kws.connected() && inputQueue.length > 0) {
      clearInputQueue()
      return
    }

    if (imeBridge) {
      data = imeBridge.transformOutgoing(data)
      ctrlArmed = imeBridge.getStickyModifiers().ctrl
    } else if (ctrlArmed) {
      data = ctrlify(data)
      ctrlArmed = false
      onCtrl(false)
    }

    enqueueInputPayload(data)
  }

  // Insert text into a writable terminal even if a modal (e.g. PathBrowserDialog) temporarily borrowed focus.
  function insertText(data: string): boolean {
    if (disposed || !isWritable || dormantState?.active || typeof data !== 'string' || !data) return false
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

  // Native WS v2 pipelined input queue that NEVER drops buffered keystrokes on transient error.
  function pumpInput() {
    if (disposed || !isWritable || inputQueue.length === 0) return

    if (wire === 'bytes' && kws.connected()) {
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

    // HTTP fallback via POST /api/v2/blocks/input when WS is temporarily disconnected
    if (httpSending) return
    if (!kws.isOnline()) return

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
    kBlockInput({
      node_ip: s.node_ip,
      name: s.name,
      hex: hexParts.join(' '),
      window: s.window,
      pane: s.pane,
    })
      .then((d) => {
        const sentSet = new Set(batchItems)
        inputQueue = inputQueue.filter((it) => !sentSet.has(it))
        emitQueued()
        if (!d.ok) say('按键没落下去：' + (d.error || ''))
      })
      .catch((e: Error) => {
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

  function handleTermEvent(ev: TermEventFrame) {
    const kind = String(ev.type || ev.t || '')
    if (kind === 'resize') {
      const cols = Number(ev.cols)
      const rows = Number(ev.rows)
      if (cols >= 2 && rows >= 2) {
        far = { cols, rows }
        farSure = true
        geomAsked = ''
        setGeom(localGeom())
        notifyMobileState()
      }
    } else if (kind === 'seq_gap') {
      if (ev.reason === 'recovery_paint') return
      pendingGapReset = true
      resetTerminalState()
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
    } else if (kind === 'session_dormant') {
      // Non-destructive dormancy: NEVER reset/clear scrollback or selection.
      applyDormantState({
        active: true,
        provider: typeof ev.provider === 'string' ? ev.provider : undefined,
        boundSessionId:
          typeof ev.bound_session_id === 'string' ? ev.bound_session_id : undefined,
        cwd: typeof ev.cwd === 'string' ? ev.cwd : undefined,
        reason: typeof ev.reason === 'string' ? ev.reason : undefined,
      })
    } else if (kind === 'session_woken') {
      pendingGapReset = false
      applyDormantState(null)
      emitWaiting(null)
      say('')
    }
  }

  function drainInflightSnapshotQueue(expectedGen: number) {
    while (inflightSnapshotQueue.length > 0) {
      if (disposed || subGen !== expectedGen || inflightSnapshotGen !== null) break
      const next = inflightSnapshotQueue.shift()!
      handleBinaryFrame(next)
    }
  }

  function handleBinaryFrame(frame: DecodedBinaryFrame) {
    if (disposed) return

    // While an async zlib `FTYPE_TERM_VIEWPORT` KORESNP1 decode is in flight for the current
    // subscription generation, queue subsequent binary frames in strict FIFO order.
    if (inflightSnapshotGen !== null && inflightSnapshotGen === subGen) {
      inflightSnapshotQueue.push(frame)
      return
    }

    switch (frame.ftype) {
      case FTYPE_TERM_DATA: {
        if (frame.seq > 0 && frame.seq < lastSeq) {
          break
        }
        if (frame.seq > lastSeq) lastSeq = frame.seq
        if (pendingGapReset) {
          pendingGapReset = false
          resetTerminalState()
        }
        errRetries = 0
        got += frame.payload.byteLength
        noteFirstFrame('bytes', frame.payload.byteLength)
        emitWaiting(null)
        say('')
        // Record live bytes while lazy scrollback is still hydrating so rehydration never loses output
        if (lazySbGen === subGen && !lazySbDone) {
          if (lazySbLiveBytes + frame.payload.byteLength <= LAZY_SB_LIVE_CAP_BYTES) {
            const copy = frame.payload.slice()
            lazySbLiveChunks.push(copy)
            lazySbLiveBytes += copy.byteLength
          } else {
            cancelLazyScrollback()
          }
        }
        feedPtyBytes(frame.payload)
        markReady()
        break
      }
      case FTYPE_TERM_VIEWPORT: {
        errRetries = 0
        noteFirstFrame('bytes', frame.payload.byteLength)
        emitWaiting(null)
        say('')
        const syncSnap = decodeViewportSnapshotSync(frame.payload)
        if (syncSnap) {
          applyViewportSnapshot(syncSnap, frame.seq)
        } else {
          const myGen = subGen
          inflightSnapshotGen = myGen
          void decodeViewportSnapshot(frame.payload)
            .then((snap) => {
              if (disposed || subGen !== myGen) return
              if (snap) applyViewportSnapshot(snap, frame.seq)
              inflightSnapshotGen = null
              drainInflightSnapshotQueue(myGen)
            })
            .catch(() => {
              if (disposed || subGen !== myGen) return
              inflightSnapshotGen = null
              drainInflightSnapshotQueue(myGen)
            })
        }
        break
      }
      case FTYPE_TERM_RESIZE: {
        const sz = decodeUtf8Json<TermResizeFrame>(frame.payload)
        if (sz && typeof sz.cols === 'number' && typeof sz.rows === 'number') {
          far = { cols: Math.max(2, sz.cols | 0), rows: Math.max(2, sz.rows | 0) }
          farSure = true
          geomAsked = ''
          setGeom(localGeom())
          notifyMobileState()
        }
        break
      }
      case FTYPE_TERM_RESUME_ACK: {
        const info = decodeUtf8Json<TermResumeAck>(frame.payload)
        const ackSeq = Math.max(frame.seq, info?.seq || 0)
        // Only advance lastSeq immediately when there is no trailing TERM_DATA delta frame
        // (delta_bytes === 0). When delta_bytes > 0, the immediately following TERM_DATA
        // frame carries head_seq and advances lastSeq upon delivery.
        const deltaBytes = typeof info?.delta_bytes === 'number' ? info.delta_bytes : 0
        if (deltaBytes === 0 && ackSeq > lastSeq) {
          lastSeq = ackSeq
        }
        pendingGapReset = false
        errRetries = 0
        noteFirstFrame('bytes', frame.payload.byteLength)
        emitWaiting(null)
        say('')
        if (info && typeof info.cols === 'number' && typeof info.rows === 'number') {
          far = { cols: Math.max(2, info.cols | 0), rows: Math.max(2, info.rows | 0) }
          farSure = true
          geomAsked = ''
          setGeom(localGeom())
          notifyMobileState()
        }
        markReady()
        break
      }
      case FTYPE_TERM_SCROLLBACK: {
        const chunk = decodeUtf8Json<ScrollbackChunk>(frame.payload)
        handleScrollbackChunk(chunk)
        break
      }
      case FTYPE_TERM_EVENT: {
        const ev = decodeUtf8Json<TermEventFrame>(frame.payload)
        if (ev) handleTermEvent(ev)
        break
      }
      default:
        break
    }
  }

  function noteFirstFrame(activeWire: string, bytes = 0) {
    if (firstFrameLoggedGen === subGen) return
    firstFrameLoggedGen = subGen
    trackTelemetry('term_first_frame', {
      session: s.name,
      wire: activeWire,
      ttff_ms: attachStartedAt > 0 ? Math.max(0, Date.now() - attachStartedAt) : 0,
      bytes,
      mobile_mode: mobileDisplayMode,
    })
  }

  function subscribe(isResume = false) {
    unsub()
    subGen += 1
    attachStartedAt = Date.now()
    if (!isResume) {
      got = 0
      lastSeq = 0
      farSure = false
      far = null
    }
    downs = 0
    wire = 'bytes'

    const wsState = kws.transportState()
    trackTelemetry('term_attach_start', {
      session: s.name,
      ws_state: wsState,
      resume: isResume,
      mobile_mode: mobileDisplayMode,
    })

    if (!kws.isOnline()) {
      emitWaiting({
        visible: true,
        mode: 'offline',
        reason: '无网络连接',
        detail: '等待网络恢复，可自由滚动查看本地历史',
        canRetry: true,
      })
    }

    const geom = (m: any) => {
      far = { cols: Math.max(2, m.cols | 0), rows: Math.max(2, m.rows | 0) }
      farSure = true
      geomAsked = ''
      setGeom(localGeom())
      fitGeom()
      notifyMobileState()
    }

    const subId = kws.sub(id, s.node_ip, s.name, {
      window: s.window,
      pane: s.pane,
      wantScrollback: false,
      getSinceSeq: () => lastSeq,
      onHelloReady: (restarted) => {
        if (restarted) {
          lastSeq = 0
          got = 0
          pendingGapReset = true
          cancelLazyScrollback()
        }
        // Reset inflight input items so pending keystrokes are replayed with the same client_seq
        for (const it of inputQueue) it.inflight = false
      },
      onBinaryFrame: handleBinaryFrame,
      geom,
      term_input_ack: (ack) => {
        const cseq = Number(ack.client_seq)
        if (cseq > 0) {
          if (ack.ok === false && ack.error === 'in_flight') {
            // Backpressure / in-flight retry per PROTOCOL_V2 §2.1.1: preserve exact order & retry
            const hit = inputQueue.find((it) => it.clientSeq === cseq)
            if (hit) hit.inflight = false
            setTimeout(() => {
              if (!disposed) pumpInput()
            }, 40)
            return
          }
          inputQueue = inputQueue.filter((it) => it.clientSeq !== cseq)
          emitQueued()
          if (ack.ok === false && ack.error) {
            say('按键被拒：' + String(ack.error))
          }
          pumpInput()
        }
      },
      err: (m) => {
        if (!(stream && stream.id === id)) return
        const errMsg = String(m.error || '实时流中断')
        kws.unsub(id)
        stream = null
        if (disposed) return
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
          if (!disposed && !stream) subscribe(lastSeq > 0)
        }, delay)
      },
      end: () => {
        if (!(stream && stream.id === id)) return
        kws.unsub(id)
        stream = null
        if (disposed) return
        const delay = Math.min(800 * 2 ** Math.min(errRetries, 4), 8000)
        errRetries += 1
        emitWaiting({
          visible: true,
          mode: 'reconnecting',
          reason: '实时流已断开，正在重连…',
          detail: '本地历史可自由滚动',
          canRetry: true,
        })
        retryTimer = setTimeout(() => {
          retryTimer = 0
          if (!disposed && !stream) subscribe(lastSeq > 0)
        }, delay)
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
        if (!(stream && stream.id === id)) return
        downs += 1
        for (const item of inputQueue) item.inflight = false
        emitQueued()
        trackTelemetry('term_disconnect', {
          session: s.name,
          wire: 'bytes',
          reason: reason || '',
          downs,
          had_data: got > 0,
        })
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
        geomAsked = ''
        if (focused && visible && !disposed) {
          kws.focusTerm(id)
        }
        if (!visible && !disposed && wire === 'bytes' && stream) {
          renderingPaused = true
          if (pausedForHidden) {
            kws.pauseTerm(id)
          } else if (!hiddenPauseTimer) {
            hiddenPauseTimer = setTimeout(() => {
              hiddenPauseTimer = 0
              if (!visible && !disposed && wire === 'bytes' && stream) {
                pausedForHidden = true
                kws.pauseTerm(id)
              }
            }, HIDDEN_PAUSE_MS)
          }
        }
        pumpInput()
      },
      _alive: () => {
        if (disposed || !(stream && stream.id === id)) return
        emitWaiting(null)
        say('')
      },
    })

    stream = { kind: 'ws', id, subId }
    if (focused && visible && kws.connected()) {
      kws.focusTerm(id)
    }

    // Re-pause hidden tabs on initial hidden mount or reconnect while hidden
    if (!visible && !disposed) {
      renderingPaused = true
      if (isResume) {
        pausedForHidden = true
        kws.pauseTerm(id)
      } else if (!hiddenPauseTimer) {
        hiddenPauseTimer = setTimeout(() => {
          hiddenPauseTimer = 0
          if (!visible && !disposed && wire === 'bytes' && stream) {
            pausedForHidden = true
            kws.pauseTerm(id)
          }
        }, HIDDEN_PAUSE_MS)
      }
    }
  }

  function unsub() {
    subGen += 1
    cancelLazyScrollback()
    inflightSnapshotGen = null
    inflightSnapshotQueue = []
    if (retryTimer) {
      clearTimeout(retryTimer)
      retryTimer = 0
    }
    if (hiddenPauseTimer) {
      clearTimeout(hiddenPauseTimer)
      hiddenPauseTimer = 0
    }
    pausedForHidden = false
    if (stream) {
      kws.unsub(stream.id)
      stream = null
    }
    wire = ''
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
    // 1. Custom keyboard handling: Copy Mode, CJK IME bypass, global Kore shortcuts,
    //    OSC 133 prompt jump, Cmd+C/Ctrl+C, Kitty Keyboard Protocol (CSI u), Shift tracking
    term.attachCustomKeyEventHandler((ev) => {
      shiftHeld = ev.shiftKey
      if (copyMode.isActive()) {
        // Always suppress xterm PTY processing while Copy Mode is active;
        // un-stopped shortcuts (e.g. ⇧⌘C / Ctrl+Shift+C) bubble cleanly to App.tsx.
        copyMode.handleKeyEvent(ev)
        return false
      }
      if (ev.type !== 'keydown') return true

      // CJK / IME safety gate (`xterm#6112` safe): NEVER intercept ANY IME composing event!
      // Must run BEFORE dormant key interception so confirming an IME candidate with Enter
      // (`isComposing` / `keyCode === 229`) never triggers wake or calls preventDefault().
      if (isImeComposingEvent(ev)) {
        return true
      }

      // Immortal dormant mode: wheel / PageUp / PageDown / Copy Mode scrolling and selection copy
      // stay 100% functional; bare Enter requests wake on writable sessions; stray printable keys
      // never reach the dead PTY.
      if (dormantState?.active) {
        if (isGlobalKoreShortcut(ev)) return false
        if (
          (ev.key || '').toLowerCase() === 'c' &&
          (ev.ctrlKey || ev.metaKey) &&
          !ev.shiftKey &&
          !ev.altKey
        ) {
          if (term.hasSelection()) doCopySelection()
          return false
        }
        if (ev.key === 'PageUp' || ev.key === 'PageDown') {
          // Let xterm scroll the preserved viewport directly (never sends data in normal buffer).
          return true
        }
        if (ev.key === 'Enter' && !ev.ctrlKey && !ev.metaKey && !ev.altKey && !ev.shiftKey) {
          ev.preventDefault()
          if (isWritable) opts.onRequestWake?.()
          return false
        }
        // Block everything else from queuing stray input.
        ev.preventDefault()
        return false
      }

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

      // CJK-safe Kitty Keyboard Protocol (`CSI u`) chords for Agent CLIs
      // (Shift+Enter, Ctrl+Enter, Alt+Enter, Ctrl+Backspace)
      const kittySeq = kittyKeyboard.encodeKeyEvent(ev, term.buffer.active.type === 'alternate')
      if (kittySeq !== null) {
        ev.preventDefault()
        input(kittySeq)
        return false
      }

      return true
    })

    // 1b. Kitty Keyboard Protocol CSI parser handlers (`CSI > / < / = / ? u`)
    disposeKittyParser = kittyKeyboard.registerParserHandlers(term, (reply) => {
      if (isWritable && !disposed) {
        enqueueInputPayload(reply)
      }
    })

    // 2. DEC private mode tracking (DECCKM ?1, DECTCEM ?25, Bracketed Paste ?2004, mouse modes, alt-screen)
    const MOUSE_TRACKING_MODES = new Set([1000, 1001, 1002, 1003])
    const MOUSE_MODES = new Set([1000, 1001, 1002, 1003, 1005, 1006, 1015, 1016])
    const handleDecMode = (enable: boolean) => (params: (number | number[])[]) => {
      let mobileStateDirty = false
      for (const p of params) {
        const n = Array.isArray(p) ? p[0] : p
        if (n === 1) {
          decckmActive = enable
        }
        if (n === 25) {
          cursorVisible = enable
          if (enable) modeBits |= MODE_CURSOR_VISIBLE
          else modeBits &= ~MODE_CURSOR_VISIBLE
          emitCursorMetric(true)
        }
        if (n === 2004) {
          bracketedPasteActive = enable
          if (enable) modeBits |= MODE_BRACKETED_PASTE
          else modeBits &= ~MODE_BRACKETED_PASTE
          mobileStateDirty = true
        }
        if (n === 1049 || n === 1047 || n === 47) {
          if (enable) {
            modeBits |= MODE_ALT_SCREEN
            modeBits &= ~MODE_CANONICAL_ECHO
            predictedEchoCols = 0
            cancelLazyScrollback()
          } else {
            modeBits &= ~MODE_ALT_SCREEN
          }
          mobileStateDirty = true
        }
        if (MOUSE_TRACKING_MODES.has(n)) {
          if (enable) {
            activeMouseTrackingModes.add(n)
            modeBits |= MODE_MOUSE_ANY
            modeBits &= ~MODE_CANONICAL_ECHO
            predictedEchoCols = 0
          } else {
            activeMouseTrackingModes.delete(n)
            if (activeMouseTrackingModes.size === 0) {
              modeBits &= ~MODE_MOUSE_ANY
            }
          }
        }
      }
      if (mobileStateDirty) {
        notifyMobileState()
        // If keyboard is open in mobile `fit` mode and app entered/exited alt-screen, re-evaluate Dual Keyboard-Geometry Rule!
        if (isMobileActive() && mobileDisplayMode === 'fit' && mobileKeyboardOpen) {
          fitGeom()
        }
      }
      // In 'native' mode (default per REX-38) and not in Mobile Selection Mode, pass DEC mouse tracking to fullscreen TUIs;
      // in 'select' mode or Mobile Selection Mode, swallow DEC mouse tracking so bare drags select text.
      if (mouseModeGet() === 'native' && !mobileSelectionMode) return false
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
      const sel = data.slice(0, semi) || 'c'
      const payload = data.slice(semi + 1)

      if (payload === '?') {
        const readPolicy = osc52ReadPolicyGet()
        if (readPolicy === 'deny') return true
        const performRead = async () => {
          try {
            const clip = (await navigator.clipboard?.readText?.()) ?? ''
            const b64 = encodeBase64Utf8(clip)
            if (isWritable && !disposed) {
              enqueueInputPayload(`\x1b]52;${sel};${b64}\x07`)
            }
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

  // iOS Safari & Android Gboard / CJK IME Hardening Bridge + REX `openKeyboardManually` lock
  imeBridge = new MobileImeBridge({
    textarea: term.textarea ?? (host.querySelector('.xterm-helper-textarea') as HTMLTextAreaElement | null),
    isMobileEnv: isMobileActive,
    getPrefs: () => mobileKeyboardPrefs,
    onDirectInput: (data) => input(data),
    onModifiersChange: (mods) => {
      ctrlArmed = mods.ctrl !== 'off'
      onCtrl(ctrlArmed)
      notifyMobileState()
    },
    onDirectKeyboardChange: () => {
      notifyMobileState()
    },
    onStickyModifiersCleared: (mods) => {
      ctrlArmed = mods.ctrl
      onCtrl(mods.ctrl)
      notifyMobileState()
    },
  })

  // Track Shift key globally while pointer interacts with terminal for Shift-hold mouse bypass,
  // and always reset shiftHeld on window blur / visibility hide so Shift-hold never sticks.
  const onShiftKey = (ev: KeyboardEvent) => {
    shiftHeld = ev.shiftKey
  }
  const onWindowBlur = () => {
    shiftHeld = false
  }
  const onVisibilityChange = () => {
    if (document.hidden) {
      shiftHeld = false
      // Auto-disown mobile `fit` ownership when PWA/tab goes to background so desktop reclaims width!
      if (isMobileActive() && borrowed) {
        release()
      }
      return
    }
    if (disposed || !visible) return
    if (isMobileActive() && mobileDisplayMode === 'fit' && !dormantState?.active) {
      fitGeom()
    }
  }
  const onPointerDown = (ev: PointerEvent) => {
    shiftHeld = ev.shiftKey
    recordLastFocusedTerm(winId, ctl)
    kws.focusTerm(id)
  }
  const onFocusIn = () => {
    recordLastFocusedTerm(winId, ctl)
    kws.focusTerm(id)
  }
  // P2-2: Invalidate cached cell metrics & re-emit cursor metric on host scroll (mobile pan / desktop scroll)
  const onHostScroll = () => {
    if (disposed) return
    cachedCellMetrics = null
    emitCursorMetric(true)
    if (copyMode.isActive() && copyMode.getBlockRange()) {
      emitCopyBlockOverlay()
    }
  }
  window.addEventListener('keydown', onShiftKey, { passive: true })
  window.addEventListener('keyup', onShiftKey, { passive: true })
  window.addEventListener('blur', onWindowBlur)
  document.addEventListener('visibilitychange', onVisibilityChange)
  host.addEventListener('pointerdown', onPointerDown, { capture: true, passive: true })
  host.addEventListener('focusin', onFocusIn, { capture: true, passive: true })
  host.addEventListener('scroll', onHostScroll, { passive: true })

  // Helper for mobile raw PTY output (works even when focus is in MobileTerminalDock textarea)
  const sendRawToPty = (data: string, sendOpts?: { bypassModifiers?: boolean }) => {
    if (disposed || !isWritable || typeof data !== 'string' || !data) return
    if (copyMode.isActive()) return
    if (dormantState?.active) {
      // Wake on submit (bare Enter, mobile compose payload with newline, etc.) instead of
      // silently dropping the user's intent; all other input is discarded until woken.
      if (data.includes('\r') || data.includes('\n')) opts.onRequestWake?.()
      return
    }
    if (data === '\x1b' && !kws.connected() && inputQueue.length > 0) {
      clearInputQueue()
      return
    }
    let outgoing = data
    if (!sendOpts?.bypassModifiers) {
      outgoing = imeBridge ? imeBridge.transformOutgoing(data) : ctrlArmed ? ctrlify(data) : data
      if (imeBridge) {
        ctrlArmed = imeBridge.getStickyModifiers().ctrl
      } else if (ctrlArmed) {
        ctrlArmed = false
        onCtrl(false)
      }
    }
    enqueueInputPayload(outgoing)
  }

  // 120Hz Touch Craft Controller (axis-locked pan/scroll, Coast-Tap rule, alt-screen scroll synthesis,
  // 2-finger pinch-to-zoom font scaling, and Selection Mode passthrough)
  touchGestures = new TouchGestureController({
    host,
    getTerm: () => term,
    getDisplayMode: () => mobileDisplayMode,
    isSelectionMode: () => mobileSelectionMode,
    isMouseTrackingActive: () =>
      (modeBits & MODE_MOUSE_ANY) !== 0 || term.modes.mouseTrackingMode !== 'none',
    isDecckmActive: () => decckmActive,
    getFontSize: () => term.options.fontSize ?? fontGet(),
    onPinchFontChange: (nextFontPx, committed) => {
      const clamped = clampMobileFontSize(nextFontPx)
      if (term.options.fontSize !== clamped) {
        term.options.fontSize = clamped
        setGeom(localGeom())
        if (mobileDisplayMode === 'fit') fitGeom()
        notifyMobileState()
      }
      if (committed) {
        fontSet(clamped)
        broadcastTerminalSettings()
      }
      opts.onPinchZoomBadge?.(committed ? null : clamped)
    },
    onTapTerminal: () => {
      // REX `openKeyboardManually`: tapping `.xterm` on touch does NOT pop soft keyboard unless opted out
      if (isMobileActive() && !mobileKeyboardPrefs.openKeyboardManually && isWritable) {
        imeBridge?.focusDirectKeyboard()
      }
    },
    sendRaw: sendRawToPty,
  })
  // Reset ONLY this pane's WebGL render model + redraw viewport WITHOUT clearing the
  // shared @xterm/addon-webgl TextureAtlas singleton (clearing the shared atlas from one
  // pane leaves sibling split panes with stale UV coordinates -> garbled glyphs!).
  const resetLocalWebglModel = () => {
    if (disposed) return
    cachedCellMetrics = null
    lastEmittedCursor = null
    try {
      const renderer = (term as any)._core?._renderService?._renderer?.value
      if (renderer && typeof renderer.clear === 'function') {
        renderer.clear()
      }
      term.refresh(0, Math.max(0, term.rows - 1))
    } catch {
      /* ignore */
    }
    emitCursorMetric(true)
  }
  webglModelResetters.add(resetLocalWebglModel)

  // Live DPR (`window.matchMedia`) refit + coordinated shared-atlas refresh across all split panes
  let dprMq: MediaQueryList | null = null
  const refreshAtlasAndRefit = () => {
    if (disposed) return
    cachedCellMetrics = null
    lastEmittedCursor = null
    try {
      webgl?.clearTextureAtlas()
    } catch {
      /* ignore */
    }
    try {
      term.clearTextureAtlas()
    } catch {
      /* ignore */
    }
    // Synchronize all sibling WebGL panes whose render models share the same TextureAtlas!
    scheduleAllWebglModelResets()
    setGeom(localGeom())
    if (focused) fitGeom()
    emitCursorMetric(true)
  }
  const onDprChange = () => {
    if (disposed) return
    bindDprListener()
    refreshAtlasAndRefit()
  }
  const bindDprListener = () => {
    if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') return
    if (dprMq) {
      dprMq.removeEventListener('change', onDprChange)
      dprMq = null
    }
    const dpr = window.devicePixelRatio || 1
    dprMq = window.matchMedia(`(resolution: ${dpr}dppx)`)
    dprMq.addEventListener('change', onDprChange)
  }
  bindDprListener()
  ensureFontsReadyHook()

  const teardownDom = () => {
    webglModelResetters.delete(resetLocalWebglModel)
    window.removeEventListener('keydown', onShiftKey)
    window.removeEventListener('keyup', onShiftKey)
    window.removeEventListener('blur', onWindowBlur)
    document.removeEventListener('visibilitychange', onVisibilityChange)
    if (dprMq) {
      dprMq.removeEventListener('change', onDprChange)
      dprMq = null
    }
    host.removeEventListener('pointerdown', onPointerDown, { capture: true })
    host.removeEventListener('focusin', onFocusIn, { capture: true })
    host.removeEventListener('scroll', onHostScroll)
    if (ensureCursorRaf) {
      cancelAnimationFrame(ensureCursorRaf)
      ensureCursorRaf = 0
    }
    touchGestures?.dispose()
    touchGestures = null
    imeBridge?.dispose()
    imeBridge = null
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

  // Default to crisp DOM renderer on coarse-touch / mobile devices when renderer === 'auto'
  // (avoids DPR=3 4096px mobile GPU texture cap blank screens & iOS WebGL background evictions).
  function wantsWebglForPane(): boolean {
    if (isCoarseTouchDevice() && rendererGet() === 'auto') return false
    return wantsWebgl()
  }

  // WebGL2 LRU Pool (`MAX_WEBGL_PANES = 4`):
  // Focused panes acquire WebGL2; oldest unfocused/hidden panes release cleanly back to DOM/Canvas.
  // NEVER calls global `markWebglContextLost()` to poison GPU rendering or `backdrop-blur`!
  function releaseWebgl() {
    webglPoolRemove(id)
    if (!webgl) return
    const gl = webgl
    webgl = null
    try {
      gl.dispose()
    } catch {
      /* ignore */
    }
    cachedCellMetrics = null
    emitCursorMetric(true)
  }

  function mountWebgl() {
    if (disposed || !visible || !wantsWebglForPane()) return
    if (webgl) {
      webglPoolTouch(id)
      return
    }
    // Don't evict an active/focused pane just to give WebGL2 to an unfocused background tile
    if (!focused && webglPool.size >= MAX_WEBGL_PANES) return
    const acquired = webglPoolAcquire({
      key: id,
      isFocused: () => focused,
      isVisible: () => visible,
      release: releaseWebgl,
      lastUsedAt: 0,
    })
    if (!acquired) return
    try {
      const gl = new WebglAddon()
      gl.onContextLoss(() => {
        // Local per-pane fallback ONLY — never poison GPU / backdrop-blur globally!
        trackTelemetry('term_webgl_fallback', { session: s.name, reason: 'context_loss' })
        webglPoolRemove(id)
        if (webgl === gl) webgl = null
        try {
          gl.dispose()
        } catch {
          /* ignore */
        }
        cachedCellMetrics = null
        emitCursorMetric(true)
      })
      // Guard against @xterm/addon-webgl's shared TextureAtlas page evictions/rebuilds
      // leaving sibling split panes with stale UV coordinates!
      gl.onChangeTextureAtlas(() => scheduleAllWebglModelResets())
      gl.onRemoveTextureAtlasCanvas(() => scheduleAllWebglModelResets())
      term.loadAddon(gl)
      webgl = gl
      // Ensure any sibling WebGL panes redraw cleanly if mounting mutated the shared atlas
      scheduleAllWebglModelResets()
    } catch {
      webglPoolRemove(id)
      webgl = null
    }
  }
  mountWebgl()

  term.attachCustomWheelEventHandler((ev) => !ev.ctrlKey)
  installTerminalProtocols()
  subscribe(false)
  setGeom(localGeom())

  const mobileHandle: TerminalMobileHandle = {
    sendRaw(data: string, sendOpts?: { bypassModifiers?: boolean }) {
      sendRawToPty(data, sendOpts)
    },
    sendBracketedText(text: string, submit = false) {
      if (disposed || !isWritable || typeof text !== 'string') return
      if (dormantState?.active) {
        // Mobile compose submission while dormant wakes instead of silently dropping.
        if (submit || text.includes('\r') || text.includes('\n')) opts.onRequestWake?.()
        return
      }
      if (copyMode.isActive()) copyMode.exit()
      const { payload, usedBracketedPaste } = formatBracketedPastePayload(
        text,
        bracketedPasteActive,
      )
      if (payload) {
        enqueueInputPayload(payload)
      }
      if (submit) {
        if (usedBracketedPaste) {
          if (bracketedSubmitTimer) clearTimeout(bracketedSubmitTimer)
          bracketedSubmitTimer = setTimeout(() => {
            bracketedSubmitTimer = 0
            if (!disposed && isWritable) enqueueInputPayload('\r')
          }, 24)
        } else {
          enqueueInputPayload('\r')
        }
      }
    },
    sendArrow(dir: 'up' | 'down' | 'left' | 'right', count = 1) {
      const n = Math.max(1, Math.min(32, Math.floor(count)))
      const code =
        dir === 'up' ? 'A' : dir === 'down' ? 'B' : dir === 'right' ? 'C' : 'D'
      const seq = decckmActive ? `\x1bO${code}` : `\x1b[${code}`
      sendRawToPty(seq.repeat(n), { bypassModifiers: true })
    },
    focusDirectKeyboard() {
      if (disposed || !isWritable) return
      focused = true
      recordLastFocusedTerm(winId, ctl)
      kws.focusTerm(id)
      term.options.disableStdin = false
      imeBridge?.focusDirectKeyboard()
      emitCursorMetric(true)
      notifyMobileState()
    },
    blurDirectKeyboard() {
      imeBridge?.blurDirectKeyboard()
      notifyMobileState()
    },
    setDisplayMode(mode: MobileDisplayMode) {
      const clean = saveMobileDisplayMode(mode)
      if (mobileDisplayMode === clean) return
      const wasFit = mobileDisplayMode === 'fit'
      mobileDisplayMode = clean
      if (wasFit && clean !== 'fit' && borrowed) {
        release()
      }
      setGeom(localGeom())
      if (clean === 'fit') {
        fitGeom()
      }
      ensureCursorInHostView(true)
      notifyMobileState()
    },
    setSelectionMode(enabled: boolean) {
      const clean = Boolean(enabled)
      if (mobileSelectionMode === clean) return
      mobileSelectionMode = clean
      host.dataset.selectionMode = clean ? 'true' : 'false'
      if (clean) {
        touchGestures?.stopMomentum()
      }
      notifyMobileState()
    },
    setKeyboardOpen(open: boolean) {
      const clean = Boolean(open)
      if (mobileKeyboardOpen === clean) return
      mobileKeyboardOpen = clean
      if (isMobileActive()) {
        // P0-2 & REX Dual Keyboard-Geometry Rule:
        // - Re-evaluate vertical overflow whenever viewport height changes with keyboard open/close
        // - In `fit` + Normal Screen: freeze PTY rows and keep cursor scrolled in view
        // - In `fit` + Alt-Screen (vim/htop): resize PTY rows cleanly above keyboard
        if (mobileDisplayMode === 'fit') {
          if (clean && term.buffer.active.type !== 'alternate') {
            applyMobilePresentation()
            try {
              term.scrollToBottom()
            } catch {
              /* ignore */
            }
            ensureCursorInHostView(true)
          } else {
            fitGeom()
            if (clean) ensureCursorInHostView(true)
          }
        } else {
          applyMobilePresentation()
          if (clean) ensureCursorInHostView(true)
        }
      }
    },
    setKeyboardPrefs(prefs: Partial<MobileKeyboardPrefs>) {
      mobileKeyboardPrefs = saveMobileKeyboardPrefs(prefs)
      imeBridge?.applyAttributes()
      notifyMobileState()
    },
    setFontSize(px: number) {
      const clamped = clampMobileFontSize(px)
      fontSet(clamped)
      if (term.options.fontSize !== clamped) {
        term.options.fontSize = clamped
        setGeom(localGeom())
        if (mobileDisplayMode === 'fit') fitGeom()
        notifyMobileState()
      }
      broadcastTerminalSettings()
    },
    setModifierState(key: 'ctrl' | 'alt', state: ModifierState) {
      if (imeBridge) {
        imeBridge.setModifierState(key, state)
      } else if (key === 'ctrl') {
        ctrlArmed = state !== 'off'
        onCtrl(ctrlArmed)
        notifyMobileState()
      }
    },
    setStickyModifiers(mods: { ctrl: boolean | ModifierState; alt: boolean | ModifierState }) {
      if (imeBridge) {
        imeBridge.setModifiers(mods)
      } else {
        ctrlArmed = mods.ctrl !== false && mods.ctrl !== 'off'
        onCtrl(ctrlArmed)
        notifyMobileState()
      }
    },
    getState: getMobileState,
    subscribe(fn: (st: TerminalMobileState) => void) {
      mobileSubscribers.add(fn)
      return () => {
        mobileSubscribers.delete(fn)
      }
    },
  }

  const ctl: KoreTerminal = {
    focus(domFocus = true) {
      focused = true
      recordLastFocusedTerm(winId, ctl)
      kws.focusTerm(id)
      term.options.disableStdin = !isWritable
      term.options.cursorBlink = isWritable && cursorBlinkGet() && !hasCustomPersistentCursor()
      if (visible && wantsWebglForPane()) {
        mountWebgl()
      }
      if (domFocus && !imeBridge?.shouldBlockImplicitFocus()) {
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
      geomAsked = ''
      term.options.disableStdin = true
      term.options.cursorBlink = false
      if (resizeDebounceTimer) {
        clearTimeout(resizeDebounceTimer)
        resizeDebounceTimer = 0
      }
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
    setWritable(nextWritable: boolean) {
      const clean = !!nextWritable
      if (isWritable === clean) return
      isWritable = clean
      if (focused) {
        term.options.disableStdin = !isWritable
        term.options.cursorBlink = isWritable && cursorBlinkGet() && !hasCustomPersistentCursor()
        if (isWritable) {
          fitGeom()
          pumpInput()
        }
      }
      emitCursorMetric(true)
    },
    setDormant(nextDormant: DormantState | null) {
      applyDormantState(nextDormant)
    },
    // P0-4: Update live mobile flag when viewport crosses mobile breakpoint, re-sync IME attributes & geometry
    setMobile(nextMobile: boolean) {
      const clean = Boolean(nextMobile)
      if (mobileFlag === clean) return
      mobileFlag = clean
      mobileKeyboardPrefs = loadMobileKeyboardPrefs()
      mobileDisplayMode = isMobileActive() ? loadMobileDisplayMode() : 'fit'
      imeBridge?.applyAttributes()
      setGeom(localGeom())
      fitGeom()
      notifyMobileState()
    },
    setVisible(nextVisible: boolean) {
      if (visible === nextVisible) return
      visible = nextVisible
      if (!visible) {
        // Pause DOM/WebGL painting immediately & release WebGL slot — NEVER unsub() or wipe scrollback!
        renderingPaused = true
        releaseWebgl()
        touchGestures?.stopMomentum()
        // Auto-disown mobile `fit` ownership on hide so desktop viewer immediately reclaims full width!
        if (isMobileActive() && borrowed) {
          release()
        }
        if (resizeDebounceTimer) {
          clearTimeout(resizeDebounceTimer)
          resizeDebounceTimer = 0
        }
        if (!hiddenPauseTimer && wire === 'bytes' && stream) {
          hiddenPauseTimer = setTimeout(() => {
            hiddenPauseTimer = 0
            if (!visible && !disposed && wire === 'bytes' && stream) {
              pausedForHidden = true
              kws.pauseTerm(id)
            }
          }, HIDDEN_PAUSE_MS)
        }
      } else {
        if (hiddenPauseTimer) {
          clearTimeout(hiddenPauseTimer)
          hiddenPauseTimer = 0
        }
        renderingPaused = false
        if (pausedForHidden && !disposed) {
          pausedForHidden = false
          if (wire === 'bytes' && stream) {
            kws.resumeTerm(id, lastSeq)
          }
        }
        flushPausedRenderBuffer()
        if (wantsWebglForPane() && (focused || webglPool.size < MAX_WEBGL_PANES)) {
          mountWebgl()
        }
        const myGen = subGen
        // P0-1: Wait for xterm's async WriteBuffer to paint flushed paused chunks before resizing!
        term.write('', () => {
          if (disposed || subGen !== myGen || !visible) return
          if (pendingSnapshotScrollToBottom) {
            pendingSnapshotScrollToBottom = false
            term.scrollToBottom()
          }
          setGeom(localGeom())
          if (focused) fitGeom()
          emitCursorMetric(true)
        })
      }
    },
    send(data: string) {
      sendRawToPty(data)
    },
    insertText,
    setCtrl(on: boolean) {
      const nextState: ModifierState = on ? 'armed' : 'off'
      if (imeBridge) {
        imeBridge.setModifierState('ctrl', nextState)
      } else {
        ctrlArmed = !!on
        onCtrl(ctrlArmed)
        notifyMobileState()
      }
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
        if (!disposed && !kws.connected()) {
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
    getMobileHandle() {
      return mobileHandle
    },
    setFont(px: number) {
      if (term.options.fontSize !== px) {
        term.options.fontSize = px
        if (webgl) scheduleAllWebglModelResets()
        setGeom(localGeom())
        fitGeom()
        notifyMobileState()
      }
    },
    applyRenderer() {
      const want = wantsWebglForPane()
      if (want && !webgl && visible) {
        mountWebgl()
      } else if (!want && webgl) {
        releaseWebgl()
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
      term.options.cursorStyle = cursorStyleGet()
      term.options.cursorWidth = Math.max(1, Math.round(cursorThicknessGet()))
      term.options.cursorBlink = focused && isWritable && cursorBlinkGet() && !hasCustomPersistentCursor()
      if (webgl) scheduleAllWebglModelResets()
      syncViewportTransparency()
      emitCursorMetric(true)
    },
    applySettings() {
      if (disposed) return
      let geometryDirty = false
      const nextFont = fontGet()
      if (term.options.fontSize !== nextFont) {
        term.options.fontSize = nextFont
        geometryDirty = true
      }
      const nextFontFamily = resolveTermFontFamily()
      if (term.options.fontFamily !== nextFontFamily) {
        term.options.fontFamily = nextFontFamily
        geometryDirty = true
      }
      const nextLineHeight = lineHeightGet()
      if (term.options.lineHeight !== nextLineHeight) {
        term.options.lineHeight = nextLineHeight
        geometryDirty = true
      }
      const nextScrollback = scrollbackGet()
      if (term.options.scrollback !== nextScrollback) {
        term.options.scrollback = nextScrollback
      }
      ctl.applyRenderer()
      ctl.applyMouseMode()
      ctl.applyTheme()
      if (geometryDirty) {
        cachedCellMetrics = null
        lastEmittedCursor = null
        try {
          webgl?.clearTextureAtlas()
        } catch {
          /* ignore */
        }
        try {
          term.clearTextureAtlas()
        } catch {
          /* ignore */
        }
        // Synchronize all sibling WebGL panes sharing @xterm/addon-webgl's singleton TextureAtlas
        scheduleAllWebglModelResets()
        setGeom(localGeom())
        fitGeom()
        notifyMobileState()
      }
    },
    dispose() {
      disposed = true
      cancelLazyScrollback()
      registry.delete(ctl)
      if (activeFocusedTerminal === ctl) activeFocusedTerminal = null
      syncOutput.dispose()
      pausedRenderChunks = []
      pausedRenderBytes = 0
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
      if (bracketedSubmitTimer) {
        clearTimeout(bracketedSubmitTimer)
        bracketedSubmitTimer = 0
      }
      mobileSubscribers.clear()
      unsubMobilePrefs()
      unsubTheme()
      try {
        disposeKittyParser?.()
        disposeKittyParser = null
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
      releaseWebgl()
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
