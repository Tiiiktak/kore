import { useSyncExternalStore } from 'react'

// Theme: light | dark | auto, stored in localStorage 'kore.theme'. Applies by toggling the
// `.dark` class on <html> (shadcn/Tailwind dark variant). Mirrors the old board's contract.
export type Theme = 'light' | 'dark' | 'auto'
export type ResolvedTheme = 'light' | 'dark'

const KEY = 'kore.theme'
const listeners = new Set<() => void>()

let mediaQuery: MediaQueryList | null = null
let listening = false

function emit(): void {
  for (const fn of listeners) fn()
}

function handleMediaChange(): void {
  applyTheme()
  emit()
}

function handleStorage(e: StorageEvent): void {
  if (e.key === KEY) {
    applyTheme()
    emit()
  }
}

function ensureExternalListeners(): void {
  if (listening || typeof window === 'undefined') return
  listening = true
  try {
    if (typeof window.matchMedia === 'function') {
      mediaQuery = window.matchMedia('(prefers-color-scheme: dark)')
      mediaQuery.addEventListener('change', handleMediaChange)
    }
    window.addEventListener('storage', handleStorage)
  } catch {
    /* ignore */
  }
}

function teardownExternalListeners(): void {
  if (!listening) return
  listening = false
  try {
    mediaQuery?.removeEventListener('change', handleMediaChange)
    mediaQuery = null
    window.removeEventListener('storage', handleStorage)
  } catch {
    /* ignore */
  }
}

export function getTheme(): Theme {
  try {
    const v = localStorage.getItem(KEY)
    if (v === 'light' || v === 'dark' || v === 'auto') return v
  } catch {
    /* ignore */
  }
  return 'auto'
}

export function prefersDark(): boolean {
  try {
    return typeof matchMedia === 'function' && matchMedia('(prefers-color-scheme: dark)').matches
  } catch {
    return false
  }
}

export function isDark(t: Theme = getTheme()): boolean {
  return t === 'dark' || (t === 'auto' && prefersDark())
}

export function getResolvedTheme(): 'light' | 'dark' {
  return isDark() ? 'dark' : 'light'
}

export function applyTheme(t: Theme = getTheme()): void {
  if (typeof document === 'undefined') return
  const dark = isDark(t)
  document.documentElement.classList.toggle('dark', dark)
  const meta = document.querySelector('meta[name="theme-color"]')
  if (meta) meta.setAttribute('content', dark ? '#050506' : '#ffffff')
}

export function setTheme(t: Theme): void {
  try {
    localStorage.setItem(KEY, t)
  } catch {
    /* ignore */
  }
  applyTheme(t)
  emit()
}

export function subscribeTheme(fn: () => void): () => void {
  listeners.add(fn)
  ensureExternalListeners()
  return () => {
    listeners.delete(fn)
    if (listeners.size === 0) teardownExternalListeners()
  }
}

export function useResolvedTheme(): 'light' | 'dark' {
  return useSyncExternalStore(subscribeTheme, getResolvedTheme, () => 'light')
}
