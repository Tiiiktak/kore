import { applyLanguageToDom, readStoredLanguageFallback } from './i18n.ts'
import type {
  AppPrefs,
  UiSplitNode,
} from './types'

export const DEFAULT_PREFS: AppPrefs = {
  theme: 'dark',
  language: 'system',
  density: 'comfortable',
  fontSize: 13,
  fontFamily:
    '"JetBrains Mono", "SF Mono", "Fira Code", ui-monospace, SFMono-Regular, Menlo, monospace',
  scrollback: 10000,
  cursorStyle: 'block',
  mobileReflow: true,
  soundEnabled: false,
  defaultNodeIp: '',
  defaultCwd: '',
  sidebarGroupBy: 'workspace',
}

export function cn(...inputs: Array<string | false | null | undefined>): string {
  let out = ''
  for (let i = 0; i < inputs.length; i++) {
    const v = inputs[i]
    if (v) out = out ? `${out} ${v}` : v
  }
  return out
}

export function uid(prefix = 'id'): string {
  const g = globalThis.crypto
  if (g && typeof g.randomUUID === 'function') {
    return `${prefix}-${g.randomUUID().slice(0, 12)}`
  }
  return `${prefix}-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 8)}`
}

export function clamp(n: number, min: number, max: number): number {
  if (!Number.isFinite(n)) return min
  return Math.max(min, Math.min(max, n))
}

export function normalizePath(p: string): string {
  const s = (p || '').trim()
  if (!s || s === '/') return s || '/'
  return s.replace(/\/+$/, '') || '/'
}

export function basenamePath(p: string): string {
  const norm = normalizePath(p)
  if (norm === '/' || !norm) return norm || '~'
  const idx = norm.lastIndexOf('/')
  return idx >= 0 ? norm.slice(idx + 1) || '/' : norm
}

export function shortPath(p: string): string {
  const norm = normalizePath(p)
  const parts = norm.split('/').filter(Boolean)
  if (parts.length <= 2) return norm
  return `…/${parts.slice(-2).join('/')}`
}

export function sessionKey(nodeIp: string, name: string): string {
  return `${nodeIp || 'local'}::${name}`
}

export function projectKey(nodeIp: string, cwd: string): string {
  return `${nodeIp || 'local'}::${normalizePath(cwd || '~')}`
}

export function normalizeBaseUrl(raw: string): string {
  const trimmed = (raw || '').trim()
  if (!trimmed) {
    return typeof window !== 'undefined' && window.location?.origin
      ? window.location.origin.replace(/\/+$/, '')
      : ''
  }
  const withProto = /^https?:\/\//i.test(trimmed) ? trimmed : `http://${trimmed}`
  return withProto.replace(/\/+$/, '')
}

export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return '0 B'
  const units = ['B', 'KB', 'MB', 'GB', 'TB']
  let val = bytes
  let i = 0
  while (val >= 1024 && i < units.length - 1) {
    val /= 1024
    i++
  }
  return `${val >= 10 || i === 0 ? Math.round(val) : val.toFixed(1)} ${units[i]}`
}

export function formatAgo(epochSec?: number): string {
  if (!epochSec || !Number.isFinite(epochSec)) return ''
  const nowSec = epochSec > 1e12 ? Date.now() : Date.now() / 1000
  const diff = Math.max(0, Math.floor(epochSec > 1e12 ? (nowSec - epochSec) / 1000 : nowSec - epochSec))
  if (diff < 60) return `${diff}s`
  if (diff < 3600) return `${Math.floor(diff / 60)}m`
  if (diff < 86400) return `${Math.floor(diff / 3600)}h`
  return `${Math.floor(diff / 86400)}d`
}

export function applyThemeToDom(theme: 'dark' | 'light'): void {
  if (typeof document === 'undefined') return
  const isLight = theme === 'light'
  document.documentElement.classList.toggle('light', isLight)
  document.documentElement.classList.toggle('dark', !isLight)
  const meta = document.querySelector('meta[name="theme-color"]')
  if (meta) meta.setAttribute('content', isLight ? '#f3f4f6' : '#111114')
  try {
    localStorage.setItem('kore.v2.theme', theme)
  } catch {
    /* ignore */
  }
}

export function applyDensityToDom(density: 'comfortable' | 'compact'): void {
  if (typeof document !== 'undefined') {
    document.documentElement.dataset.density = density
  }
  try {
    localStorage.setItem('kore.v2.density', density)
  } catch {
    /* ignore */
  }
}

export function readStoredPrefsFallback(): Partial<AppPrefs> {
  if (typeof localStorage === 'undefined') return {}
  const out: Partial<AppPrefs> = {}
  try {
    const density = localStorage.getItem('kore.v2.density')
    if (density === 'comfortable' || density === 'compact') out.density = density
    const scrollbackRaw = localStorage.getItem('kore.v2.scrollback')
    if (scrollbackRaw) {
      const n = Number(scrollbackRaw)
      if (Number.isFinite(n) && n >= 100 && n <= 100_000) out.scrollback = Math.round(n)
    }
    const cursorStyle = localStorage.getItem('kore.v2.cursorStyle')
    if (cursorStyle === 'block' || cursorStyle === 'bar' || cursorStyle === 'underline') {
      out.cursorStyle = cursorStyle
    }
    const language = readStoredLanguageFallback()
    if (language) out.language = language
  } catch {
    /* ignore */
  }
  return out
}

export function persistTerminalLocalPrefs(prefs: Partial<AppPrefs>): void {
  if (typeof localStorage === 'undefined') return
  try {
    if (prefs.density) localStorage.setItem('kore.v2.density', prefs.density)
    if (typeof prefs.scrollback === 'number') localStorage.setItem('kore.v2.scrollback', String(prefs.scrollback))
    if (prefs.cursorStyle) localStorage.setItem('kore.v2.cursorStyle', prefs.cursorStyle)
    if (prefs.language) applyLanguageToDom(prefs.language)
  } catch {
    /* ignore */
  }
}

export function playNotificationChime(): void {
  try {
    const AudioCtx =
      window.AudioContext || (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext
    if (!AudioCtx) return
    const ctx = new AudioCtx()
    const osc = ctx.createOscillator()
    const gain = ctx.createGain()
    osc.type = 'sine'
    osc.frequency.setValueAtTime(587.33, ctx.currentTime)
    osc.frequency.exponentialRampToValueAtTime(880, ctx.currentTime + 0.09)
    gain.gain.setValueAtTime(0.001, ctx.currentTime)
    gain.gain.exponentialRampToValueAtTime(0.06, ctx.currentTime + 0.015)
    gain.gain.exponentialRampToValueAtTime(0.0001, ctx.currentTime + 0.22)
    osc.connect(gain)
    gain.connect(ctx.destination)
    osc.start()
    osc.stop(ctx.currentTime + 0.24)
    osc.onended = () => {
      ctx.close().catch(() => undefined)
    }
  } catch {
    /* ignore */
  }
}

export function collectPaneIds(node: UiSplitNode, out: string[] = []): string[] {
  if (node.type === 'pane') {
    out.push(node.paneId)
    return out
  }
  collectPaneIds(node.a, out)
  collectPaneIds(node.b, out)
  return out
}

export function splitTreeHasPane(node: UiSplitNode, paneId: string): boolean {
  if (node.type === 'pane') return node.paneId === paneId
  return splitTreeHasPane(node.a, paneId) || splitTreeHasPane(node.b, paneId)
}

export function splitPaneInTree(
  node: UiSplitNode,
  targetPaneId: string,
  newPaneId: string,
  dir: 'row' | 'col',
  ratio = 0.5,
): UiSplitNode {
  if (node.type === 'pane') {
    if (node.paneId !== targetPaneId) return node
    return {
      type: 'split',
      id: uid('sp'),
      dir,
      ratio: clamp(ratio, 0.1, 0.9),
      a: node,
      b: { type: 'pane', paneId: newPaneId },
    }
  }
  if (splitTreeHasPane(node.a, targetPaneId)) {
    return { ...node, a: splitPaneInTree(node.a, targetPaneId, newPaneId, dir, ratio) }
  }
  if (splitTreeHasPane(node.b, targetPaneId)) {
    return { ...node, b: splitPaneInTree(node.b, targetPaneId, newPaneId, dir, ratio) }
  }
  return node
}

export function removePaneFromTree(node: UiSplitNode, paneId: string): UiSplitNode | null {
  if (node.type === 'pane') {
    return node.paneId === paneId ? null : node
  }
  if (splitTreeHasPane(node.a, paneId)) {
    const nextA = removePaneFromTree(node.a, paneId)
    return nextA ? { ...node, a: nextA } : node.b
  }
  if (splitTreeHasPane(node.b, paneId)) {
    const nextB = removePaneFromTree(node.b, paneId)
    return nextB ? { ...node, b: nextB } : node.a
  }
  return node
}

export function updateSplitRatioInTree(
  node: UiSplitNode,
  splitId: string,
  ratio: number,
): UiSplitNode {
  if (node.type === 'pane') return node
  const nextRatio = node.id === splitId ? clamp(ratio, 0.1, 0.9) : node.ratio
  const a = updateSplitRatioInTree(node.a, splitId, ratio)
  const b = updateSplitRatioInTree(node.b, splitId, ratio)
  if (nextRatio === node.ratio && a === node.a && b === node.b) return node
  return { ...node, ratio: nextRatio, a, b }
}

export function balanceSplitTree(node: UiSplitNode): UiSplitNode {
  if (node.type === 'pane') return node
  return { ...node, ratio: 0.5, a: balanceSplitTree(node.a), b: balanceSplitTree(node.b) }
}
