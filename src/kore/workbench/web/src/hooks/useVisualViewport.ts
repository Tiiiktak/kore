import { useEffect, useSyncExternalStore } from 'react'

// Unified Visual Viewport & Virtual Keyboard detector for iOS Safari 17/18/26 + Android Chrome.
// Handles BOTH:
//   - iOS Safari (`resizes-visual`): `visualViewport.height` shrinks while `window.innerHeight`
//     stays fixed, and `visualViewport.offsetTop` may jump > 0 (and stick after dismissal!).
//   - Android Chrome (`interactive-widget=resizes-content`): BOTH `window.innerHeight` and
//     `visualViewport.height` shrink together, so `innerHeight - vv.height` is 0!
//
// Solution: track orientation-aware baseline full height (`portrait` vs `landscape`), derive
// `keyboardInset = max(0, baseline - vv.height)` and `keyboardOpen = keyboardInset > 110`,
// write `--vv-h`, `--vv-top`, `--vv-kb` + `data-kb-open` onto `<html>`, and snap stuck iOS
// rubber-band `offsetTop` back to `window.scrollTo(0, 0)` after keyboard dismissal.

export interface VisualViewportSnapshot {
  height: number
  offsetTop: number
  scale: number
  keyboardInset: number
  keyboardOpen: boolean
}

const KEYBOARD_OPEN_THRESHOLD_PX = 110

let listenersAttached = false
let refCount = 0
let rafId = 0
let snapTimerId = 0
let prevKeyboardOpen = false

const baselineByOrient: { portrait: number; landscape: number } = {
  portrait: 0,
  landscape: 0,
}

let snapshot: VisualViewportSnapshot = readInitialSnapshot()
const listeners = new Set<() => void>()

// P1-3: Derive true physical orientation from screen.orientation / matchMedia / screen dims,
// NEVER from `window.innerWidth > window.innerHeight` (which flips portrait -> landscape on Android
// Chrome `resizes-content` when the soft keyboard shrinks `window.innerHeight` below `innerWidth`!).
function getOrientation(): 'portrait' | 'landscape' {
  if (typeof window === 'undefined') return 'portrait'
  try {
    const orientType = window.screen?.orientation?.type
    if (typeof orientType === 'string' && orientType) {
      return orientType.startsWith('landscape') ? 'landscape' : 'portrait'
    }
  } catch {
    /* ignore */
  }
  try {
    if (typeof window.matchMedia === 'function') {
      if (window.matchMedia('(orientation: landscape)').matches) return 'landscape'
      if (window.matchMedia('(orientation: portrait)').matches) return 'portrait'
    }
  } catch {
    /* ignore */
  }
  try {
    if (
      typeof window.screen !== 'undefined' &&
      window.screen.width > 0 &&
      window.screen.height > 0
    ) {
      return window.screen.width > window.screen.height ? 'landscape' : 'portrait'
    }
  } catch {
    /* ignore */
  }
  return window.innerWidth > window.innerHeight ? 'landscape' : 'portrait'
}

function readInitialSnapshot(): VisualViewportSnapshot {
  if (typeof window === 'undefined') {
    return { height: 0, offsetTop: 0, scale: 1, keyboardInset: 0, keyboardOpen: false }
  }
  const vv = window.visualViewport
  const h = Math.round(vv ? vv.height : window.innerHeight)
  const top = Math.round(vv ? vv.offsetTop : 0)
  const scale = vv ? vv.scale : 1
  const orient = getOrientation()
  baselineByOrient[orient] = Math.max(baselineByOrient[orient], window.innerHeight, h)
  return { height: h, offsetTop: top, scale, keyboardInset: 0, keyboardOpen: false }
}

function isEditableElement(el: Element | null): boolean {
  if (!el) return false
  if (el instanceof HTMLTextAreaElement || el instanceof HTMLInputElement || el instanceof HTMLSelectElement) {
    return true
  }
  return el instanceof HTMLElement && el.isContentEditable
}

function scheduleIosScrollSnap(): void {
  if (typeof window === 'undefined') return
  const snap = () => {
    if (window.scrollY !== 0 || window.scrollX !== 0 || (window.visualViewport?.offsetTop ?? 0) > 0) {
      window.scrollTo(0, 0)
    }
  }
  requestAnimationFrame(snap)
  if (snapTimerId) window.clearTimeout(snapTimerId)
  snapTimerId = window.setTimeout(() => {
    snapTimerId = 0
    if (!isEditableElement(document.activeElement)) {
      snap()
    }
  }, 120)
}

function applyCssVars(next: VisualViewportSnapshot): void {
  if (typeof document === 'undefined') return
  const root = document.documentElement
  if (next.height > 0) {
    root.style.setProperty('--vv-h', `${next.height}px`)
  }
  root.style.setProperty('--vv-top', `${next.offsetTop}px`)
  root.style.setProperty('--vv-kb', `${next.keyboardOpen ? next.keyboardInset : 0}px`)
  root.dataset.kbOpen = next.keyboardOpen ? '1' : '0'
}

function syncNow(): void {
  rafId = 0
  if (typeof window === 'undefined') return
  const vv = window.visualViewport
  const rawHeight = vv ? vv.height : window.innerHeight
  const rawTop = vv ? vv.offsetTop : 0
  const scale = vv ? Math.round(vv.scale * 1000) / 1000 : 1
  const height = Math.max(1, Math.round(rawHeight))
  const offsetTop = Math.max(0, Math.round(rawTop))

  const orient = getOrientation()
  const layoutDelta = Math.max(0, Math.round(window.innerHeight - height))
  const candidateBaseline = Math.max(window.innerHeight, height)
  // Update orientation baseline whenever viewport grows (e.g. browser chrome hides or keyboard closes).
  if (baselineByOrient[orient] === 0 || candidateBaseline > baselineByOrient[orient]) {
    baselineByOrient[orient] = candidateBaseline
  }
  // P1-3: When no editable element is focused and visual viewport matches layout viewport (layoutDelta === 0),
  // unconditionally re-anchor baseline so split-screen, desktop window shrink, or Android keyboard dismiss
  // can NEVER leave `keyboardOpen=true` stuck!
  if (!isEditableElement(document.activeElement) && layoutDelta === 0) {
    baselineByOrient[orient] = candidateBaseline
  }

  const rawKb = Math.max(0, Math.round(baselineByOrient[orient] - height))
  // Also consider classic iOS visual-vs-layout delta in case baseline wasn't captured pre-keyboard
  const keyboardInset = Math.max(rawKb, layoutDelta)
  const keyboardOpen = keyboardInset > KEYBOARD_OPEN_THRESHOLD_PX

  if (prevKeyboardOpen && !keyboardOpen) {
    scheduleIosScrollSnap()
  }
  prevKeyboardOpen = keyboardOpen

  const next: VisualViewportSnapshot = {
    height,
    offsetTop,
    scale,
    keyboardInset: keyboardOpen ? keyboardInset : 0,
    keyboardOpen,
  }

  applyCssVars(next)

  if (
    next.height !== snapshot.height ||
    next.offsetTop !== snapshot.offsetTop ||
    next.scale !== snapshot.scale ||
    next.keyboardInset !== snapshot.keyboardInset ||
    next.keyboardOpen !== snapshot.keyboardOpen
  ) {
    snapshot = next
    for (const fn of listeners) fn()
  }
}

function scheduleSync(): void {
  if (typeof window === 'undefined') return
  if (!rafId) {
    rafId = requestAnimationFrame(syncNow)
  }
}

function onOrientationChange(): void {
  // Reset baselines on rotation so new portrait/landscape heights calibrate cleanly.
  baselineByOrient.portrait = 0
  baselineByOrient.landscape = 0
  scheduleSync()
  window.setTimeout(scheduleSync, 150)
  window.setTimeout(scheduleSync, 350)
}

function onFocusOut(): void {
  // After an input blurs on iOS Safari, wait a tick to see if focus moved to another input.
  window.setTimeout(() => {
    if (!isEditableElement(document.activeElement)) {
      scheduleIosScrollSnap()
      scheduleSync()
    }
  }, 60)
}

function attachGlobalListeners(): void {
  if (listenersAttached || typeof window === 'undefined') return
  listenersAttached = true
  const vv = window.visualViewport
  vv?.addEventListener('resize', scheduleSync)
  vv?.addEventListener('scroll', scheduleSync)
  window.addEventListener('resize', scheduleSync)
  window.addEventListener('orientationchange', onOrientationChange)
  window.screen?.orientation?.addEventListener?.('change', onOrientationChange)
  window.addEventListener('focusout', onFocusOut)
  syncNow()
}

function detachGlobalListeners(): void {
  if (!listenersAttached || typeof window === 'undefined') return
  listenersAttached = false
  const vv = window.visualViewport
  vv?.removeEventListener('resize', scheduleSync)
  vv?.removeEventListener('scroll', scheduleSync)
  window.removeEventListener('resize', scheduleSync)
  window.removeEventListener('orientationchange', onOrientationChange)
  window.screen?.orientation?.removeEventListener?.('change', onOrientationChange)
  window.removeEventListener('focusout', onFocusOut)
  if (rafId) {
    cancelAnimationFrame(rafId)
    rafId = 0
  }
  if (snapTimerId) {
    window.clearTimeout(snapTimerId)
    snapTimerId = 0
  }
}

function subscribe(fn: () => void): () => void {
  listeners.add(fn)
  refCount += 1
  if (refCount === 1) attachGlobalListeners()
  return () => {
    listeners.delete(fn)
    refCount = Math.max(0, refCount - 1)
    if (refCount === 0) detachGlobalListeners()
  }
}

function getSnapshot(): VisualViewportSnapshot {
  return snapshot
}

export function useVisualViewport(): VisualViewportSnapshot {
  const state = useSyncExternalStore(subscribe, getSnapshot, getSnapshot)
  useEffect(() => {
    scheduleSync()
  }, [])
  return state
}
