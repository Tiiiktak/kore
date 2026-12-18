// Mobile Display Sync, Multi-Device Width Protection & Shared Mobile Terminal Contract.
// - Implements REX / VibeTunnel Passive Desktop Mirror (`pan` | `zoom` | `fit`) so opening
//   a 140-col desktop Claude/Codex/AGY session on a 390px phone NEVER crushes desktop layout.
// - Implements REX Dual Keyboard-Geometry Rule: in `fit` mode while keyboard is open,
//   Normal Screen freezes PTY rows (zero SIGWINCH redraws); Alt-Screen resizes above keyboard.
// - Exports the shared `TerminalMobileHandle` / `TerminalMobileState` contract consumed by
//   `TerminalView` and `MobileTerminalDock`, plus React 19 `useSyncExternalStore`-safe
//   reactive snapshots for mobile display & keyboard preferences.
import { readJsonStorage, readStringStorage, writeJsonStorage, writeStringStorage } from '@/lib/storage'

export type MobileDisplayMode = 'pan' | 'zoom' | 'fit'
export const DEFAULT_MOBILE_DISPLAY_MODE: MobileDisplayMode = 'fit'
export type ModifierState = 'off' | 'armed' | 'locked'

export interface TerminalModifierStates {
  ctrl: ModifierState
  alt: ModifierState
}

export interface MobileKeyboardPrefs {
  openKeyboardManually: boolean // default true ONLY on coarse touch devices (never locks desktop!)
  autocorrect: boolean          // default false
  keepKeyboardOpen: boolean     // default false
}

export interface TerminalMobileState {
  displayMode: MobileDisplayMode
  selectionMode: boolean
  fontSize: number
  remoteCols: number
  remoteRows: number
  altScreen: boolean
  bracketedPaste: boolean
  keyboardPrefs: MobileKeyboardPrefs
  modifiers: TerminalModifierStates
  directKeyboardActive: boolean
}

export interface TerminalMobileHandle {
  sendRaw: (data: string, opts?: { bypassModifiers?: boolean }) => void
  sendBracketedText: (text: string, submit?: boolean) => void
  sendArrow: (dir: 'up' | 'down' | 'left' | 'right', count?: number) => void
  focusDirectKeyboard: () => void
  blurDirectKeyboard: () => void
  setDisplayMode: (mode: MobileDisplayMode) => void
  setSelectionMode: (enabled: boolean) => void
  setKeyboardOpen: (open: boolean) => void
  setKeyboardPrefs: (prefs: Partial<MobileKeyboardPrefs>) => void
  setFontSize: (px: number) => void
  setModifierState: (key: 'ctrl' | 'alt', state: ModifierState) => void
  setStickyModifiers: (mods: { ctrl: boolean | ModifierState; alt: boolean | ModifierState }) => void
  getState: () => TerminalMobileState
  subscribe: (fn: (st: TerminalMobileState) => void) => () => void
}

const MOBILE_DISPLAY_MODE_KEY = 'kore.term.mobileDisplayMode'
const MOBILE_KB_PREFS_KEY = 'kore.term.mobileKeyboardPrefs'

export const MOBILE_FONT_MIN = 8
export const MOBILE_FONT_MAX = 24
export const MOBILE_SCALE_MIN = 0.35
export const MOBILE_SCALE_MAX = 2.0

export function isCoarseTouchDevice(): boolean {
  if (typeof window === 'undefined') return false
  try {
    if (typeof window.matchMedia === 'function') {
      if (window.matchMedia('(pointer: coarse)').matches) return true
      if (window.matchMedia('(hover: none) and (pointer: coarse)').matches) return true
    }
  } catch {
    /* ignore */
  }
  try {
    return typeof navigator !== 'undefined' && navigator.maxTouchPoints > 0 && window.innerWidth < 1024
  } catch {
    return false
  }
}

export function isNarrowMobileViewport(breakpointPx = 768): boolean {
  if (typeof window === 'undefined') return false
  return window.innerWidth < breakpointPx
}

export function isMobileTerminalEnv(explicitMobile?: boolean): boolean {
  if (explicitMobile === true) return true
  if (explicitMobile === false) return isCoarseTouchDevice()
  return isCoarseTouchDevice() || isNarrowMobileViewport(768)
}

export function clampMobileFontSize(px: number): number {
  if (!Number.isFinite(px)) return 13
  return Math.max(MOBILE_FONT_MIN, Math.min(MOBILE_FONT_MAX, Math.round(px)))
}

// --- Reactive Mobile Prefs Store (useSyncExternalStore safe) -----------------------------

const mobilePrefsListeners = new Set<() => void>()

export function subscribeMobilePrefs(fn: () => void): () => void {
  mobilePrefsListeners.add(fn)
  return () => mobilePrefsListeners.delete(fn)
}

function emitMobilePrefsChange(): void {
  for (const fn of mobilePrefsListeners) {
    try {
      fn()
    } catch {
      /* ignore */
    }
  }
}

function readDisplayModeUncached(
  fallback: MobileDisplayMode = DEFAULT_MOBILE_DISPLAY_MODE,
): MobileDisplayMode {
  const v = readStringStorage(MOBILE_DISPLAY_MODE_KEY)
  if (v === 'pan' || v === 'zoom' || v === 'fit') return v
  return fallback
}

function readKeyboardPrefsUncached(): MobileKeyboardPrefs {
  const defaults: MobileKeyboardPrefs = {
    // P0-4: Strictly default to coarse touch devices so narrow non-touch desktop windows are NEVER readOnly-locked!
    openKeyboardManually: isCoarseTouchDevice(),
    autocorrect: false,
    keepKeyboardOpen: false,
  }
  const parsed = readJsonStorage<Partial<MobileKeyboardPrefs> | null>(MOBILE_KB_PREFS_KEY, null)
  if (!parsed || typeof parsed !== 'object') return defaults
  return {
    openKeyboardManually:
      typeof parsed.openKeyboardManually === 'boolean'
        ? parsed.openKeyboardManually
        : defaults.openKeyboardManually,
    autocorrect:
      typeof parsed.autocorrect === 'boolean' ? parsed.autocorrect : defaults.autocorrect,
    keepKeyboardOpen:
      typeof parsed.keepKeyboardOpen === 'boolean'
        ? parsed.keepKeyboardOpen
        : defaults.keepKeyboardOpen,
  }
}

let cachedDisplayModeSnapshot: MobileDisplayMode = readDisplayModeUncached(
  DEFAULT_MOBILE_DISPLAY_MODE,
)
let cachedKeyboardPrefsSnapshot: MobileKeyboardPrefs = readKeyboardPrefsUncached()

function refreshCachedSnapshots(): boolean {
  let changed = false
  const nextMode = readDisplayModeUncached(DEFAULT_MOBILE_DISPLAY_MODE)
  if (nextMode !== cachedDisplayModeSnapshot) {
    cachedDisplayModeSnapshot = nextMode
    changed = true
  }
  const nextKb = readKeyboardPrefsUncached()
  if (
    nextKb.openKeyboardManually !== cachedKeyboardPrefsSnapshot.openKeyboardManually ||
    nextKb.autocorrect !== cachedKeyboardPrefsSnapshot.autocorrect ||
    nextKb.keepKeyboardOpen !== cachedKeyboardPrefsSnapshot.keepKeyboardOpen
  ) {
    cachedKeyboardPrefsSnapshot = nextKb
    changed = true
  }
  return changed
}

if (typeof window !== 'undefined') {
  window.addEventListener('storage', (ev) => {
    if (ev.key === MOBILE_DISPLAY_MODE_KEY || ev.key === MOBILE_KB_PREFS_KEY) {
      if (refreshCachedSnapshots()) emitMobilePrefsChange()
    }
  })
}

export function getMobileDisplayModeSnapshot(): MobileDisplayMode {
  return cachedDisplayModeSnapshot
}

export function getMobileKeyboardPrefsSnapshot(): MobileKeyboardPrefs {
  return cachedKeyboardPrefsSnapshot
}

export function loadMobileKeyboardPrefs(): MobileKeyboardPrefs {
  const next = readKeyboardPrefsUncached()
  if (
    next.openKeyboardManually !== cachedKeyboardPrefsSnapshot.openKeyboardManually ||
    next.autocorrect !== cachedKeyboardPrefsSnapshot.autocorrect ||
    next.keepKeyboardOpen !== cachedKeyboardPrefsSnapshot.keepKeyboardOpen
  ) {
    cachedKeyboardPrefsSnapshot = next
  }
  return { ...cachedKeyboardPrefsSnapshot }
}

export function saveMobileKeyboardPrefs(
  patch: Partial<MobileKeyboardPrefs>,
): MobileKeyboardPrefs {
  const current = readKeyboardPrefsUncached()
  const next: MobileKeyboardPrefs = {
    openKeyboardManually:
      typeof patch.openKeyboardManually === 'boolean'
        ? patch.openKeyboardManually
        : current.openKeyboardManually,
    autocorrect:
      typeof patch.autocorrect === 'boolean' ? patch.autocorrect : current.autocorrect,
    keepKeyboardOpen:
      typeof patch.keepKeyboardOpen === 'boolean'
        ? patch.keepKeyboardOpen
        : current.keepKeyboardOpen,
  }
  writeJsonStorage(MOBILE_KB_PREFS_KEY, next)
  if (
    next.openKeyboardManually !== cachedKeyboardPrefsSnapshot.openKeyboardManually ||
    next.autocorrect !== cachedKeyboardPrefsSnapshot.autocorrect ||
    next.keepKeyboardOpen !== cachedKeyboardPrefsSnapshot.keepKeyboardOpen
  ) {
    cachedKeyboardPrefsSnapshot = next
    emitMobilePrefsChange()
  }
  return { ...next }
}

export function loadMobileDisplayMode(
  fallback: MobileDisplayMode = DEFAULT_MOBILE_DISPLAY_MODE,
): MobileDisplayMode {
  const next = readDisplayModeUncached(fallback)
  if (fallback === DEFAULT_MOBILE_DISPLAY_MODE && next !== cachedDisplayModeSnapshot) {
    cachedDisplayModeSnapshot = next
  }
  return next
}

export function saveMobileDisplayMode(mode: MobileDisplayMode): MobileDisplayMode {
  const clean: MobileDisplayMode =
    mode === 'zoom' || mode === 'fit' || mode === 'pan' ? mode : DEFAULT_MOBILE_DISPLAY_MODE
  writeStringStorage(MOBILE_DISPLAY_MODE_KEY, clean)
  if (clean !== cachedDisplayModeSnapshot) {
    cachedDisplayModeSnapshot = clean
    emitMobilePrefsChange()
  }
  return clean
}

export interface MobilePtyResizePolicyInput {
  mobileActive: boolean
  displayMode: MobileDisplayMode
  keyboardOpen: boolean
  altScreen: boolean
}

// Authoritative Multi-Device & Dual Keyboard-Geometry Rule:
// 1. In `pan` and `zoom` modes, mobile is a Passive Desktop Mirror -> NEVER claim `own_block('take')`.
// 2. In `fit` mode while the soft keyboard is open:
//    - Normal Screen (`altScreen === false`): FREEZE PTY rows so Claude/Codex/shell never redraws
//      or loses scroll position; viewport simply slides above the dock.
//    - Alt-Screen (`altScreen === true`, e.g. vim/htop/tmux): resize PTY rows cleanly above keyboard.
export function shouldClaimPtyOwnershipOnMobile(input: MobilePtyResizePolicyInput): boolean {
  if (!input.mobileActive) return true
  if (input.displayMode !== 'fit') return false
  if (input.keyboardOpen && !input.altScreen) return false
  return true
}

export function computeFitWidthScale(
  viewportWidth: number,
  contentWidth: number,
  minScale = MOBILE_SCALE_MIN,
  maxScale = 1,
): number {
  if (
    !Number.isFinite(viewportWidth) ||
    !Number.isFinite(contentWidth) ||
    viewportWidth <= 0 ||
    contentWidth <= 0
  ) {
    return 1
  }
  const raw = viewportWidth / contentWidth
  return Math.max(minScale, Math.min(maxScale, Math.round(raw * 1000) / 1000))
}

export function applyMobileDisplayPresentation(
  host: HTMLElement,
  mode: MobileDisplayMode,
  opts: { active: boolean; customScale?: number | null },
): number {
  const xtermEl = host.querySelector('.xterm') as HTMLElement | null
  const screenEl = host.querySelector('.xterm-screen') as HTMLElement | null

  if (!opts.active || !xtermEl) {
    if (xtermEl) {
      xtermEl.style.transform = ''
      xtermEl.style.transformOrigin = ''
      xtermEl.style.width = ''
    }
    host.style.overflowX = ''
    host.style.overflowY = ''
    host.style.removeProperty('-webkit-overflow-scrolling')
    delete host.dataset.mobileDisplay
    return 1
  }

  host.dataset.mobileDisplay = mode
  const screenHeight = screenEl ? screenEl.offsetHeight : 0

  if (mode === 'fit') {
    xtermEl.style.transform = ''
    xtermEl.style.transformOrigin = ''
    xtermEl.style.width = ''
    // P0-2: Allow vertical scrolling when frozen rows exceed shrunk viewport (e.g. keyboard open in fit mode).
    const needsOverflowY = screenHeight > host.clientHeight + 2
    host.style.overflowX = 'hidden'
    host.style.overflowY = needsOverflowY ? 'auto' : 'hidden'
    if (needsOverflowY) {
      host.style.setProperty('-webkit-overflow-scrolling', 'touch')
    } else {
      host.style.removeProperty('-webkit-overflow-scrolling')
    }
    return 1
  }

  if (mode === 'pan') {
    const scale =
      typeof opts.customScale === 'number' && Number.isFinite(opts.customScale)
        ? Math.max(MOBILE_SCALE_MIN, Math.min(MOBILE_SCALE_MAX, opts.customScale))
        : 1
    if (Math.abs(scale - 1) > 0.005) {
      xtermEl.style.transform = `scale(${scale})`
      xtermEl.style.transformOrigin = '0 0'
    } else {
      xtermEl.style.transform = ''
      xtermEl.style.transformOrigin = ''
    }
    const naturalW = screenEl ? screenEl.offsetWidth + 8 : 0
    xtermEl.style.width = naturalW > host.clientWidth ? `${naturalW}px` : ''
    const needsOverflowY = screenHeight * scale > host.clientHeight + 2
    host.style.overflowX = 'auto'
    // P0-2: Allow vertical overflow in pan mode whenever remote desktop rows exceed phone height!
    host.style.overflowY = needsOverflowY ? 'auto' : 'hidden'
    host.style.setProperty('-webkit-overflow-scrolling', 'touch')
    return scale
  }

  // mode === 'zoom': CSS-scale desktop width into phone viewport without firing PTY SIGWINCH
  const naturalW = screenEl ? screenEl.offsetWidth + 8 : xtermEl.scrollWidth
  const availW = Math.max(1, host.clientWidth - 4)
  const fitScale = computeFitWidthScale(availW, naturalW, MOBILE_SCALE_MIN, 1)
  const scale =
    typeof opts.customScale === 'number' && Number.isFinite(opts.customScale)
      ? Math.max(MOBILE_SCALE_MIN, Math.min(MOBILE_SCALE_MAX, opts.customScale))
      : fitScale

  if (Math.abs(scale - 1) > 0.005) {
    xtermEl.style.transform = `scale(${scale})`
    xtermEl.style.transformOrigin = '0 0'
    xtermEl.style.width = naturalW > 0 ? `${naturalW}px` : ''
  } else {
    xtermEl.style.transform = ''
    xtermEl.style.transformOrigin = ''
    xtermEl.style.width = ''
  }
  // P0-2: Compute overflowX from actual scaled width and allow overflowY when scaled height exceeds viewport.
  host.style.overflowX = naturalW * scale > availW + 2 ? 'auto' : 'hidden'
  host.style.overflowY = screenHeight * scale > host.clientHeight + 2 ? 'auto' : 'hidden'
  host.style.setProperty('-webkit-overflow-scrolling', 'touch')
  return scale
}
