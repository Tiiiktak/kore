// Typed adapter bridging ui-layout-eng to term-ux-eng's §6.1, §6.2, and §6.5 extensions.
// Uses runtime feature detection + localStorage fallbacks so Stream 5 compiles cleanly
// regardless of whether Stream 4 (term-ux-eng) has finished updating its files yet.

import type { ComponentType, ReactNode } from 'react'
import { TerminalView } from '@/components/terminal/TerminalView'
import { initAudioBridge } from '@/lib/term/audio-bridge'
import { kws } from '@/lib/term/kws'
import * as termSettings from '@/lib/term/settings'
import { broadcastTerminalSettings } from '@/lib/term/terminal'
import {
  getThemeById as nativeGetThemeById,
  importThemeText as nativeImportThemeText,
  listThemes as nativeListThemes,
} from '@/lib/term/themes'

// Ensure term-ux-eng's 7-sound Web Audio listener is active on `kore:notify-sound`
initAudioBridge()

export type RexCursorShader =
  | 'off'
  | 'warp'
  | 'sweep'
  | 'comet'
  | 'blaze'
  | 'blaze_tapered'
  | 'blaze_no_trail'
  | 'rainbow'
  | 'gradient'
  | 'frozen'

export interface RexTerminalThemeMeta {
  id: string
  name: string
  mode: 'dark' | 'light'
  bg: string
  fg: string
  accent: string
  palette?: string[]
  custom?: boolean
}

export interface RexTerminalViewProps {
  nodeIp: string
  name: string
  writable: boolean
  winId: string
  window?: number
  pane?: number
  focused?: boolean
  visible?: boolean
  mobile?: boolean
  reloadKey?: number
  statusBar?: ReactNode
  cwd?: string
  onProgramBgChange?: (bgHex: string | null) => void
  onActivityEvent?: (records: unknown[]) => void
}

// Cast once inside the bridge so TabGroupPanel, FloatingPanesLayer, and QuickTerminalOverlay
// can pass the full §6.1 props cleanly without fighting pre-merge TerminalView typings.
export const RexTerminalView = TerminalView as unknown as ComponentType<RexTerminalViewProps>

// ---- §6.2 kws v3 runtime bridge ----

interface KwsExtended {
  clientId?: () => string
  protocolVersion?: () => number
  pingRttMs?: () => number | null
  sendControl?: (frame: Record<string, unknown>) => boolean
  sendTermInput?: (
    id: string,
    nodeIp: string,
    name: string,
    data: string,
    opts?: { window?: number; pane?: number },
  ) => number
  ownBlock?: (
    nodeIp: string,
    name: string,
    action: 'take' | 'request' | 'disown',
    dims?: { cols: number; rows: number },
  ) => boolean
  forceReconnect?: () => void
}

const kwsExt = kws as unknown as KwsExtended

export function kwsClientId(): string {
  return typeof kwsExt.clientId === 'function' ? kwsExt.clientId() : ''
}

export function kwsProtocolVersion(): number {
  return typeof kwsExt.protocolVersion === 'function' ? kwsExt.protocolVersion() : 2
}

export function kwsPingRttMs(): number | null {
  return typeof kwsExt.pingRttMs === 'function' ? kwsExt.pingRttMs() : null
}

export function kwsSendControl(frame: Record<string, unknown>): boolean {
  if (typeof kwsExt.sendControl === 'function') {
    return kwsExt.sendControl(frame)
  }
  return false
}

export function kwsOwnBlock(
  nodeIp: string,
  name: string,
  action: 'take' | 'request' | 'disown',
  dims?: { cols: number; rows: number },
): boolean {
  if (typeof kwsExt.ownBlock === 'function') {
    return kwsExt.ownBlock(nodeIp, name, action, dims)
  }
  return kwsSendControl({
    t: 'own_block',
    node_ip: nodeIp,
    name,
    action,
    ...(dims ? { cols: dims.cols, rows: dims.rows } : {}),
  })
}

export function kwsForceReconnect(): void {
  if (typeof kwsExt.forceReconnect === 'function') {
    kwsExt.forceReconnect()
  }
}

// ---- §6.5 Terminal settings + 41 built-in themes + Ghostty/.itermcolors importer ----

const CUSTOM_THEMES_KEY = 'kore.term.customThemes'
const THEME_ID_KEY = 'kore.term.themeId'
const FORCE_PALETTE_KEY = 'kore.term.forceThemePalette'
const MIN_CONTRAST_KEY = 'kore.term.minContrast'
const CURSOR_SHADER_KEY = 'kore.term.cursorShader'
const CURSOR_THICKNESS_KEY = 'kore.term.cursorThickness'
const CURSOR_ROUNDED_KEY = 'kore.term.cursorRounded'
const COPY_SHEEN_KEY = 'kore.term.copySheen'
const PREDICTIVE_ECHO_KEY = 'kore.term.predictiveEcho'
const UNDOABLE_SECS_KEY = 'kore.term.undoableForSecs'
const SOUND_VOL_KEY = 'kore.term.soundVolume'
const OSC52_POLICY_KEY = 'kore.term.osc52Policy'
const OSC52_WRITE_POLICY_KEY = 'kore.term.osc52WritePolicy'
const OSC52_READ_POLICY_KEY = 'kore.term.osc52ReadPolicy'

export type RexOsc52WritePolicy = 'ask' | 'allow' | 'deny'
export type RexOsc52ReadPolicy = 'deny' | 'ask'

const themeChangeListeners = new Set<(id: string) => void>()

function emitThemeIdChange(id: string): void {
  for (const fn of themeChangeListeners) fn(id)
}

export const BUILTIN_TERMINAL_THEMES: RexTerminalThemeMeta[] = [
  { id: 'kore-onyx', name: 'Kore Soft Onyx', mode: 'dark', bg: '#070708', fg: '#e8e9ed', accent: '#e0a080' },
  { id: 'merino-dark', name: 'Merino Dark', mode: 'dark', bg: '#10120f', fg: '#ecebe6', accent: '#d99a6c' },
  { id: 'merino-light', name: 'Merino Light', mode: 'light', bg: '#f6f4ef', fg: '#1c1e1a', accent: '#2c5e3b' },
  { id: 'tokyo-night', name: 'Tokyo Night', mode: 'dark', bg: '#1a1b26', fg: '#c0caf5', accent: '#7aa2f7' },
  { id: 'tokyo-night-storm', name: 'Tokyo Night Storm', mode: 'dark', bg: '#24283b', fg: '#c0caf5', accent: '#7dcfff' },
  { id: 'tokyo-night-day', name: 'Tokyo Night Day', mode: 'light', bg: '#e1e2e7', fg: '#3760bf', accent: '#2e7de9' },
  { id: 'catppuccin-mocha', name: 'Catppuccin Mocha', mode: 'dark', bg: '#1e1e2e', fg: '#cdd6f4', accent: '#cba6f7' },
  { id: 'catppuccin-macchiato', name: 'Catppuccin Macchiato', mode: 'dark', bg: '#24273a', fg: '#cad3f5', accent: '#c6a0f6' },
  { id: 'catppuccin-frappe', name: 'Catppuccin Frappe', mode: 'dark', bg: '#303446', fg: '#c6d0f5', accent: '#ca9ee6' },
  { id: 'catppuccin-latte', name: 'Catppuccin Latte', mode: 'light', bg: '#eff1f5', fg: '#4c4f69', accent: '#8839ef' },
  { id: 'dracula', name: 'Dracula', mode: 'dark', bg: '#282a36', fg: '#f8f8f2', accent: '#bd93f9' },
  { id: 'nord', name: 'Nord', mode: 'dark', bg: '#2e3440', fg: '#d8dee9', accent: '#88c0d0' },
  { id: 'nord-light', name: 'Nord Light', mode: 'light', bg: '#eceff4', fg: '#2e3440', accent: '#5e81ac' },
  { id: 'gruvbox-dark', name: 'Gruvbox Dark', mode: 'dark', bg: '#282828', fg: '#ebdbb2', accent: '#fabd2f' },
  { id: 'gruvbox-light', name: 'Gruvbox Light', mode: 'light', bg: '#fbf1c7', fg: '#3c3836', accent: '#d79921' },
  { id: 'solarized-dark', name: 'Solarized Dark', mode: 'dark', bg: '#002b36', fg: '#839496', accent: '#268bd2' },
  { id: 'solarized-light', name: 'Solarized Light', mode: 'light', bg: '#fdf6e3', fg: '#657b83', accent: '#268bd2' },
  { id: 'one-dark', name: 'One Dark', mode: 'dark', bg: '#282c34', fg: '#abb2bf', accent: '#61afef' },
  { id: 'one-light', name: 'One Light', mode: 'light', bg: '#fafafa', fg: '#383a42', accent: '#4078f2' },
  { id: 'rose-pine', name: 'Rosé Pine', mode: 'dark', bg: '#191724', fg: '#e0def4', accent: '#ebbcba' },
  { id: 'rose-pine-moon', name: 'Rosé Pine Moon', mode: 'dark', bg: '#232136', fg: '#e0def4', accent: '#ea9a97' },
  { id: 'rose-pine-dawn', name: 'Rosé Pine Dawn', mode: 'light', bg: '#faf4ed', fg: '#575279', accent: '#d7827e' },
  { id: 'kanagawa-wave', name: 'Kanagawa Wave', mode: 'dark', bg: '#1f1f28', fg: '#dcd7ba', accent: '#7e9cd8' },
  { id: 'kanagawa-dragon', name: 'Kanagawa Dragon', mode: 'dark', bg: '#181616', fg: '#c5c9c5', accent: '#8ba4b0' },
  { id: 'kanagawa-lotus', name: 'Kanagawa Lotus', mode: 'light', bg: '#f2ecbc', fg: '#545464', accent: '#4d699b' },
  { id: 'github-dark', name: 'GitHub Dark', mode: 'dark', bg: '#0d1117', fg: '#c9d1d9', accent: '#58a6ff' },
  { id: 'github-light', name: 'GitHub Light', mode: 'light', bg: '#ffffff', fg: '#24292f', accent: '#0969da' },
  { id: 'everforest-dark', name: 'Everforest Dark', mode: 'dark', bg: '#2d353b', fg: '#d3c6aa', accent: '#a7c080' },
  { id: 'everforest-light', name: 'Everforest Light', mode: 'light', bg: '#fdf6e3', fg: '#5c6a72', accent: '#8da101' },
  { id: 'ayu-dark', name: 'Ayu Dark', mode: 'dark', bg: '#0b0e14', fg: '#bfbdb6', accent: '#e6b450' },
  { id: 'ayu-mirage', name: 'Ayu Mirage', mode: 'dark', bg: '#1f2430', fg: '#cccac2', accent: '#ffcc66' },
  { id: 'ayu-light', name: 'Ayu Light', mode: 'light', bg: '#f8f9fa', fg: '#5c6166', accent: '#ff9940' },
  { id: 'monokai-pro', name: 'Monokai Pro', mode: 'dark', bg: '#2d2a2e', fg: '#fcfcfa', accent: '#ffd866' },
  { id: 'vesper', name: 'Vesper', mode: 'dark', bg: '#101010', fg: '#ffffff', accent: '#ffc799' },
  { id: 'poimandres', name: 'Poimandres', mode: 'dark', bg: '#1b1e28', fg: '#a6accd', accent: '#5de4c7' },
  { id: 'flexoki-dark', name: 'Flexoki Dark', mode: 'dark', bg: '#100f0f', fg: '#cecdc3', accent: '#da702c' },
  { id: 'flexoki-light', name: 'Flexoki Light', mode: 'light', bg: '#fffcf0', fg: '#100f0f', accent: '#bc5215' },
  { id: 'nightfox', name: 'Nightfox', mode: 'dark', bg: '#192330', fg: '#cdcecf', accent: '#719cd6' },
  { id: 'carbonfox', name: 'Carbonfox', mode: 'dark', bg: '#161616', fg: '#f2f4f8', accent: '#78a9ff' },
  { id: 'oxocarbon-dark', name: 'Oxocarbon Dark', mode: 'dark', bg: '#161616', fg: '#ffffff', accent: '#33b1ff' },
  { id: 'zenburn', name: 'Zenburn', mode: 'dark', bg: '#3f3f3f', fg: '#dcdccc', accent: '#f0dfaf' },
]

function lsGet(key: string): string | null {
  try {
    return localStorage.getItem(key)
  } catch {
    return null
  }
}

function lsSet(key: string, value: string): void {
  try {
    localStorage.setItem(key, value)
  } catch {
    /* ignore */
  }
}

function loadCustomThemes(): RexTerminalThemeMeta[] {
  try {
    const raw = lsGet(CUSTOM_THEMES_KEY)
    if (!raw) return []
    const arr = JSON.parse(raw)
    return Array.isArray(arr) ? arr : []
  } catch {
    return []
  }
}

function saveCustomThemes(list: RexTerminalThemeMeta[]): void {
  lsSet(CUSTOM_THEMES_KEY, JSON.stringify(list))
}

function isDarkHex(hex: string): boolean {
  const clean = hex.replace('#', '')
  if (clean.length !== 6) return true
  const r = parseInt(clean.slice(0, 2), 16)
  const g = parseInt(clean.slice(2, 4), 16)
  const b = parseInt(clean.slice(4, 6), 16)
  return 0.2126 * r + 0.7152 * g + 0.0722 * b < 128
}

function parseGhosttyTheme(raw: string, fallbackName = 'Imported Ghostty'): RexTerminalThemeMeta | null {
  let bg = '#10120f'
  let fg = '#ecebe6'
  let accent = '#d99a6c'
  const palette: string[] = []
  let foundAny = false

  for (const rawLine of raw.split(/\r?\n/)) {
    const line = rawLine.trim()
    if (!line || line.startsWith('#')) continue
    const eq = line.indexOf('=')
    if (eq <= 0) continue
    const k = line.slice(0, eq).trim().toLowerCase()
    const v = line.slice(eq + 1).trim()
    if (k === 'background' && /^#?[0-9a-f]{6}$/i.test(v)) {
      bg = v.startsWith('#') ? v : `#${v}`
      foundAny = true
    } else if (k === 'foreground' && /^#?[0-9a-f]{6}$/i.test(v)) {
      fg = v.startsWith('#') ? v : `#${v}`
      foundAny = true
    } else if ((k === 'cursor-color' || k === 'selection-background') && /^#?[0-9a-f]{6}$/i.test(v)) {
      accent = v.startsWith('#') ? v : `#${v}`
      foundAny = true
    } else if (k === 'palette') {
      const m = /^(\d+)\s*=\s*(#?[0-9a-f]{6})$/i.exec(v)
      if (m) {
        const idx = parseInt(m[1], 10)
        const col = m[2].startsWith('#') ? m[2] : `#${m[2]}`
        palette[idx] = col
        if (idx === 4 || idx === 5) accent = col
        foundAny = true
      }
    }
  }
  if (!foundAny) return null
  const id = `custom-${Date.now().toString(36)}`
  return {
    id,
    name: fallbackName,
    mode: isDarkHex(bg) ? 'dark' : 'light',
    bg,
    fg,
    accent,
    palette: palette.length ? palette : undefined,
    custom: true,
  }
}

function parseItermColors(raw: string, fallbackName = 'Imported iTerm2'): RexTerminalThemeMeta | null {
  // Parse XML plist <key>Background Color</key><dict>...<key>Red Component</key><real>...</real>...
  const extractColor = (keyName: string): string | null => {
    const idx = raw.indexOf(`<key>${keyName}</key>`)
    if (idx < 0) return null
    const slice = raw.slice(idx, idx + 900)
    const rM = /<key>Red Component<\/key>\s*<real>([0-9.eE+-]+)<\/real>/.exec(slice)
    const gM = /<key>Green Component<\/key>\s*<real>([0-9.eE+-]+)<\/real>/.exec(slice)
    const bM = /<key>Blue Component<\/key>\s*<real>([0-9.eE+-]+)<\/real>/.exec(slice)
    if (!rM || !gM || !bM) return null
    const toHex = (s: string) =>
      Math.max(0, Math.min(255, Math.round(parseFloat(s) * 255)))
        .toString(16)
        .padStart(2, '0')
    return `#${toHex(rM[1])}${toHex(gM[1])}${toHex(bM[1])}`
  }

  const bg = extractColor('Background Color')
  const fg = extractColor('Foreground Color')
  if (!bg && !fg) return null
  const accent = extractColor('Cursor Color') || extractColor('Ansi 4 Color') || '#58a6ff'
  const palette: string[] = []
  for (let i = 0; i < 16; i++) {
    const c = extractColor(`Ansi ${i} Color`)
    if (c) palette[i] = c
  }
  const finalBg = bg || '#10120f'
  return {
    id: `custom-${Date.now().toString(36)}`,
    name: fallbackName,
    mode: isDarkHex(finalBg) ? 'dark' : 'light',
    bg: finalBg,
    fg: fg || '#ecebe6',
    accent,
    palette: palette.length ? palette : undefined,
    custom: true,
  }
}

type SettingsExt = Record<string, ((...args: any[]) => any) | undefined>
const sExt = termSettings as unknown as SettingsExt

function currentShellAppearance(): 'light' | 'dark' {
  if (typeof document === 'undefined') return 'dark'
  return document.documentElement.classList.contains('dark') ? 'dark' : 'light'
}

export function resolveTerminalSurface(themeId?: string): {
  bg: string
  fg: string
  appearance: 'light' | 'dark'
} {
  const appMode = currentShellAppearance()
  const id = themeId ?? rexTermSettings.themeIdGet()
  try {
    const meta = nativeGetThemeById(id, appMode)
    if (meta?.palette?.background) {
      return {
        bg: meta.palette.background,
        fg: meta.palette.foreground || (meta.appearance === 'light' ? '#1c1e1a' : '#e8e9ed'),
        appearance: meta.appearance,
      }
    }
  } catch {
    /* fallback below */
  }
  const fallbackId = !id || id === 'auto' ? (appMode === 'light' ? 'merino-light' : 'kore-onyx') : id
  const all = [...loadCustomThemes(), ...BUILTIN_TERMINAL_THEMES]
  const hit =
    all.find((t) => t.id === fallbackId) ||
    all.find((t) => t.id === (appMode === 'light' ? 'merino-light' : 'kore-onyx'))
  if (hit) {
    return { bg: hit.bg, fg: hit.fg, appearance: hit.mode }
  }
  return appMode === 'light'
    ? { bg: '#f6f4ef', fg: '#1c1e1a', appearance: 'light' }
    : { bg: '#070708', fg: '#e8e9ed', appearance: 'dark' }
}

/** Sync `--term-bg`, `--term-fg`, and `data-term-appearance` on `<html>` for `'auto'`, light, and dark themes. */
export function syncTerminalCssVars(themeId?: string): {
  bg: string
  fg: string
  appearance: 'light' | 'dark'
} {
  const resolved = resolveTerminalSurface(themeId)
  if (typeof document !== 'undefined') {
    const root = document.documentElement
    root.style.setProperty('--term-bg', resolved.bg)
    root.style.setProperty('--term-fg', resolved.fg)
    root.dataset.termAppearance = resolved.appearance
  }
  return resolved
}

export const rexTermSettings = {
  onThemeIdChange(fn: (id: string) => void): () => void {
    themeChangeListeners.add(fn)
    return () => themeChangeListeners.delete(fn)
  },

  themeIdGet(): string {
    if (typeof sExt.themeIdGet === 'function') return String(sExt.themeIdGet())
    return lsGet(THEME_ID_KEY) || 'auto'
  },
  themeIdSet(id: string): string {
    let res = id
    if (typeof sExt.themeIdSet === 'function') {
      res = String(sExt.themeIdSet(id))
    } else {
      lsSet(THEME_ID_KEY, id)
    }
    syncTerminalCssVars(res)
    broadcastTerminalSettings()
    emitThemeIdChange(res)
    return res
  },

  forceThemePaletteGet(): boolean {
    if (typeof sExt.forceThemePaletteGet === 'function') return Boolean(sExt.forceThemePaletteGet())
    return lsGet(FORCE_PALETTE_KEY) === '1'
  },
  forceThemePaletteSet(on: boolean): boolean {
    if (typeof sExt.forceThemePaletteSet === 'function') {
      const res = Boolean(sExt.forceThemePaletteSet(on))
      broadcastTerminalSettings()
      return res
    }
    lsSet(FORCE_PALETTE_KEY, on ? '1' : '0')
    broadcastTerminalSettings()
    return on
  },

  minContrastGet(): number {
    if (typeof sExt.minContrastGet === 'function') return Number(sExt.minContrastGet())
    const n = parseFloat(lsGet(MIN_CONTRAST_KEY) || '4.5')
    return Number.isFinite(n) ? Math.max(1, Math.min(7, n)) : 4.5
  },
  minContrastSet(ratio: number): number {
    const clamped = Math.max(1, Math.min(7, Math.round(ratio * 10) / 10))
    if (typeof sExt.minContrastSet === 'function') {
      const res = Number(sExt.minContrastSet(clamped))
      broadcastTerminalSettings()
      return res
    }
    lsSet(MIN_CONTRAST_KEY, String(clamped))
    broadcastTerminalSettings()
    return clamped
  },

  cursorShaderGet(): RexCursorShader {
    if (typeof sExt.cursorShaderGet === 'function') return sExt.cursorShaderGet() as RexCursorShader
    return (lsGet(CURSOR_SHADER_KEY) as RexCursorShader) || 'off'
  },
  cursorShaderSet(mode: RexCursorShader): RexCursorShader {
    if (typeof sExt.cursorShaderSet === 'function') {
      const res = sExt.cursorShaderSet(mode) as RexCursorShader
      broadcastTerminalSettings()
      return res
    }
    lsSet(CURSOR_SHADER_KEY, mode)
    broadcastTerminalSettings()
    return mode
  },

  cursorThicknessGet(): number {
    if (typeof sExt.cursorThicknessGet === 'function') return Number(sExt.cursorThicknessGet())
    const n = parseFloat(lsGet(CURSOR_THICKNESS_KEY) || '2')
    return Number.isFinite(n) ? Math.max(0.5, Math.min(3, Math.round(n * 2) / 2)) : 2
  },
  cursorThicknessSet(px: number): number {
    const clamped = Number.isFinite(px) ? Math.max(0.5, Math.min(3, Math.round(px * 2) / 2)) : 2
    if (typeof sExt.cursorThicknessSet === 'function') {
      const res = Number(sExt.cursorThicknessSet(clamped))
      broadcastTerminalSettings()
      return res
    }
    lsSet(CURSOR_THICKNESS_KEY, String(clamped))
    broadcastTerminalSettings()
    return clamped
  },

  cursorRoundedGet(): boolean {
    if (typeof sExt.cursorRoundedGet === 'function') return Boolean(sExt.cursorRoundedGet())
    const raw = lsGet(CURSOR_ROUNDED_KEY)
    return raw === null ? true : raw === '1'
  },
  cursorRoundedSet(on: boolean): boolean {
    if (typeof sExt.cursorRoundedSet === 'function') {
      const res = Boolean(sExt.cursorRoundedSet(on))
      broadcastTerminalSettings()
      return res
    }
    lsSet(CURSOR_ROUNDED_KEY, on ? '1' : '0')
    broadcastTerminalSettings()
    return on
  },

  osc52WritePolicyGet(): RexOsc52WritePolicy {
    if (typeof sExt.osc52WritePolicyGet === 'function') {
      const v = String(sExt.osc52WritePolicyGet())
      if (v === 'ask' || v === 'allow' || v === 'deny') return v
    }
    if (typeof sExt.osc52PolicyGet === 'function') {
      const v = String(sExt.osc52PolicyGet())
      if (v === 'ask' || v === 'allow' || v === 'deny') return v
    }
    const raw = lsGet(OSC52_WRITE_POLICY_KEY) || lsGet(OSC52_POLICY_KEY)
    return raw === 'allow' || raw === 'deny' ? raw : 'ask'
  },
  osc52WritePolicySet(policy: RexOsc52WritePolicy): RexOsc52WritePolicy {
    if (typeof sExt.osc52WritePolicySet === 'function') {
      const res = sExt.osc52WritePolicySet(policy) as RexOsc52WritePolicy
      broadcastTerminalSettings()
      return res
    }
    if (typeof sExt.osc52PolicySet === 'function') {
      sExt.osc52PolicySet(policy)
    }
    lsSet(OSC52_WRITE_POLICY_KEY, policy)
    lsSet(OSC52_POLICY_KEY, policy)
    broadcastTerminalSettings()
    return policy
  },

  osc52ReadPolicyGet(): RexOsc52ReadPolicy {
    if (typeof sExt.osc52ReadPolicyGet === 'function') {
      const v = String(sExt.osc52ReadPolicyGet())
      if (v === 'ask' || v === 'deny') return v
    }
    const raw = lsGet(OSC52_READ_POLICY_KEY)
    return raw === 'ask' ? 'ask' : 'deny'
  },
  osc52ReadPolicySet(policy: RexOsc52ReadPolicy): RexOsc52ReadPolicy {
    const clean: RexOsc52ReadPolicy = policy === 'ask' ? 'ask' : 'deny'
    if (typeof sExt.osc52ReadPolicySet === 'function') {
      const res = sExt.osc52ReadPolicySet(clean) as RexOsc52ReadPolicy
      broadcastTerminalSettings()
      return res
    }
    lsSet(OSC52_READ_POLICY_KEY, clean)
    broadcastTerminalSettings()
    return clean
  },

  osc52PolicyReset(): void {
    if (typeof sExt.osc52PolicyReset === 'function') {
      sExt.osc52PolicyReset()
    } else {
      if (typeof sExt.osc52WritePolicySet === 'function') sExt.osc52WritePolicySet('ask')
      if (typeof sExt.osc52ReadPolicySet === 'function') sExt.osc52ReadPolicySet('deny')
      if (typeof sExt.osc52PolicySet === 'function') sExt.osc52PolicySet('ask')
      lsSet(OSC52_WRITE_POLICY_KEY, 'ask')
      lsSet(OSC52_READ_POLICY_KEY, 'deny')
      lsSet(OSC52_POLICY_KEY, 'ask')
    }
    broadcastTerminalSettings()
  },

  copySheenGet(): boolean {
    if (typeof sExt.copySheenGet === 'function') return Boolean(sExt.copySheenGet())
    const raw = lsGet(COPY_SHEEN_KEY)
    return raw === null ? true : raw === '1'
  },
  copySheenSet(on: boolean): boolean {
    if (typeof sExt.copySheenSet === 'function') {
      const res = Boolean(sExt.copySheenSet(on))
      broadcastTerminalSettings()
      return res
    }
    lsSet(COPY_SHEEN_KEY, on ? '1' : '0')
    broadcastTerminalSettings()
    return on
  },

  predictiveEchoGet(): boolean {
    if (typeof sExt.predictiveEchoGet === 'function') return Boolean(sExt.predictiveEchoGet())
    return lsGet(PREDICTIVE_ECHO_KEY) === '1'
  },
  predictiveEchoSet(on: boolean): boolean {
    if (typeof sExt.predictiveEchoSet === 'function') {
      const res = Boolean(sExt.predictiveEchoSet(on))
      broadcastTerminalSettings()
      return res
    }
    lsSet(PREDICTIVE_ECHO_KEY, on ? '1' : '0')
    broadcastTerminalSettings()
    return on
  },

  undoableForSecsGet(): number {
    if (typeof sExt.undoableForSecsGet === 'function') return Number(sExt.undoableForSecsGet())
    const n = parseInt(lsGet(UNDOABLE_SECS_KEY) || '60', 10)
    return Number.isFinite(n) ? Math.max(0, Math.min(300, n)) : 60
  },
  undoableForSecsSet(secs: number): number {
    const clamped = Math.max(0, Math.min(300, Math.round(secs)))
    if (typeof sExt.undoableForSecsSet === 'function') {
      return Number(sExt.undoableForSecsSet(clamped))
    }
    lsSet(UNDOABLE_SECS_KEY, String(clamped))
    return clamped
  },

  soundVolumeGet(): number {
    if (typeof sExt.soundVolumeGet === 'function') return Number(sExt.soundVolumeGet())
    const n = parseFloat(lsGet(SOUND_VOL_KEY) || '0.65')
    return Number.isFinite(n) ? Math.max(0, Math.min(1, n)) : 0.65
  },
  soundVolumeSet(vol: number): number {
    const clamped = Math.max(0, Math.min(1, Math.round(vol * 100) / 100))
    if (typeof sExt.soundVolumeSet === 'function') {
      return Number(sExt.soundVolumeSet(clamped))
    }
    lsSet(SOUND_VOL_KEY, String(clamped))
    return clamped
  },

  listThemes(): RexTerminalThemeMeta[] {
    try {
      const native = nativeListThemes()
      if (Array.isArray(native) && native.length > 0) {
        return native.map((t) => ({
          id: t.id,
          name: t.name,
          mode: t.appearance,
          bg: t.palette.background,
          fg: t.palette.foreground,
          accent: t.palette.cursor || t.palette.blue,
          custom: t.custom,
        }))
      }
    } catch {
      /* fallback below */
    }
    const custom = loadCustomThemes()
    return [...custom, ...BUILTIN_TERMINAL_THEMES]
  },

  importThemeText(
    raw: string,
    format: 'ghostty' | 'itermcolors',
    name?: string,
  ): RexTerminalThemeMeta | null {
    try {
      const imported = nativeImportThemeText(raw, format, name)
      if (imported) {
        this.themeIdSet(imported.id)
        return {
          id: imported.id,
          name: imported.name,
          mode: imported.appearance,
          bg: imported.palette.background,
          fg: imported.palette.foreground,
          accent: imported.palette.cursor || imported.palette.blue,
          custom: true,
        }
      }
    } catch {
      /* fallback below */
    }
    const parsed =
      format === 'itermcolors'
        ? parseItermColors(raw, name || 'Imported iTerm2')
        : parseGhosttyTheme(raw, name || 'Imported Ghostty')
    if (!parsed) return null
    const existing = loadCustomThemes().filter((t) => t.name !== parsed.name)
    saveCustomThemes([parsed, ...existing].slice(0, 24))
    this.themeIdSet(parsed.id)
    return parsed
  },

  deleteCustomTheme(id: string): void {
    const next = loadCustomThemes().filter((t) => t.id !== id)
    saveCustomThemes(next)
    if (this.themeIdGet() === id) {
      this.themeIdSet('auto')
    } else {
      broadcastTerminalSettings()
      emitThemeIdChange(this.themeIdGet())
    }
  },

  broadcastSettings(): void {
    syncTerminalCssVars()
    broadcastTerminalSettings()
  },
}

// Keep --term-bg / --term-fg / data-term-appearance synchronized on boot and on html.dark toggles.
if (typeof document !== 'undefined') {
  syncTerminalCssVars()
  let lastDark = document.documentElement.classList.contains('dark')
  if (typeof MutationObserver !== 'undefined') {
    const obs = new MutationObserver(() => {
      const nextDark = document.documentElement.classList.contains('dark')
      if (nextDark !== lastDark) {
        lastDark = nextDark
        syncTerminalCssVars()
        emitThemeIdChange(rexTermSettings.themeIdGet())
      }
    })
    obs.observe(document.documentElement, { attributes: true, attributeFilter: ['class'] })
  }
}
