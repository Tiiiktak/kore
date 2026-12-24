// Terminal settings & preferences — single reactive source of truth (REX-33, REX-40, §6.5).
// Preserves all legacy localStorage keys so existing user prefs carry over cleanly.
import { useSyncExternalStore } from 'react'
import {
  readStringStorage,
  removeStringStorage,
  writeStringStorage,
} from '@/lib/storage'
import {
  listAllThemes,
  onCustomThemesChange,
  syncTermCssVarsFromTheme,
} from './themes'

const FONT_KEY = 'kore.pane.font'
const RENDERER_KEY = 'kore.pane.renderer'
const MOUSE_KEY = 'kore.pane.mouse'
const THEME_ID_KEY = 'kore.term.themeId'
const FORCE_PALETTE_KEY = 'kore.term.forceThemePalette'
const MIN_CONTRAST_KEY = 'kore.term.minContrast'
const CURSOR_SHADER_KEY = 'kore.term.cursorShader'
const CURSOR_THICKNESS_KEY = 'kore.term.cursorThickness'
const CURSOR_ROUNDED_KEY = 'kore.term.cursorRounded'
const COPY_SHEEN_KEY = 'kore.term.copySheen'
const PREDICTIVE_ECHO_KEY = 'kore.term.predictiveEcho'
const UNDOABLE_SECS_KEY = 'kore.term.undoableForSecs'
const SOUND_VOLUME_KEY = 'kore.term.soundVolume'
const OSC52_POLICY_KEY = 'kore.term.osc52Policy'
const OSC52_WRITE_POLICY_KEY = 'kore.term.osc52WritePolicy'
const OSC52_READ_POLICY_KEY = 'kore.term.osc52ReadPolicy'

// Essential terminal & UI settings
const DEFAULT_CWD_KEY = 'kore.term.defaultCwd'
const DEFAULT_NODE_IP_KEY = 'kore.term.defaultNodeIp'
const FONT_FAMILY_KEY = 'kore.term.fontFamily'
const LINE_HEIGHT_KEY = 'kore.term.lineHeight'
const SCROLLBACK_KEY = 'kore.term.scrollback'
const CURSOR_STYLE_KEY = 'kore.term.cursorStyle'
const CURSOR_BLINK_KEY = 'kore.term.cursorBlink'
const ICON_COLOR_MODE_KEY = 'kore.ui.iconColorMode'
const AUTO_TITLE_MODE_KEY = 'kore.ui.autoTitleMode'

export const TERM_FONT_MIN = 8
export const TERM_FONT_MAX = 24
export const DEFAULT_TERM_FONT_FAMILY =
  '"JetBrains Mono", ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace'

const isTouch = (() => {
  try {
    return typeof matchMedia === 'function' && matchMedia('(pointer: coarse)').matches
  } catch {
    return false
  }
})()

export function prefersReducedMotion(): boolean {
  try {
    return typeof matchMedia === 'function' && matchMedia('(prefers-reduced-motion: reduce)').matches
  } catch {
    return false
  }
}

// --- Reactive Subscription Layer ---------------------------------------------------------

const settingsListeners = new Set<() => void>()
const themeIdListeners = new Set<(id: string) => void>()

export function subscribeTermSettings(fn: () => void): () => void {
  settingsListeners.add(fn)
  return () => settingsListeners.delete(fn)
}

export function onThemeIdChange(fn: (id: string) => void): () => void {
  themeIdListeners.add(fn)
  return () => themeIdListeners.delete(fn)
}

function notifyTermSettings(): void {
  for (const fn of settingsListeners) {
    try {
      fn()
    } catch {
      /* ignore listener throw */
    }
  }
}

function notifyThemeIdChange(id: string): void {
  for (const fn of themeIdListeners) {
    try {
      fn(id)
    } catch {
      /* ignore listener throw */
    }
  }
}

// --- Font Size & Typography --------------------------------------------------------------

export function fontGet(): number {
  const raw = readStringStorage(FONT_KEY) || ''
  const f = parseFloat(raw)
  return Number.isFinite(f)
    ? Math.max(TERM_FONT_MIN, Math.min(TERM_FONT_MAX, Math.round(f)))
    : isTouch
      ? 13
      : 12
}

export function fontSet(px: number): number {
  const want = Number.isFinite(px)
    ? Math.max(TERM_FONT_MIN, Math.min(TERM_FONT_MAX, Math.round(px)))
    : fontGet()
  writeStringStorage(FONT_KEY, String(want))
  notifyTermSettings()
  return want
}

export const fontSizeGet = fontGet
export const fontSizeSet = fontSet

export function fontFamilyGet(): string {
  return readStringStorage(FONT_FAMILY_KEY) ?? ''
}

export function fontFamilySet(v: string): string {
  const clean = (v || '').trim()
  writeStringStorage(FONT_FAMILY_KEY, clean)
  notifyTermSettings()
  return clean
}

export function resolveTermFontFamily(override?: string): string {
  const custom = (override ?? fontFamilyGet()).trim()
  return custom || DEFAULT_TERM_FONT_FAMILY
}

export function lineHeightGet(): number {
  const raw = readStringStorage(LINE_HEIGHT_KEY)
  if (raw === null) return 1.2
  const n = parseFloat(raw)
  if (!Number.isFinite(n)) return 1.2
  return Math.max(1.0, Math.min(1.8, Math.round(n * 100) / 100))
}

export function lineHeightSet(v: number): number {
  const clamped = Number.isFinite(v)
    ? Math.max(1.0, Math.min(1.8, Math.round(v * 100) / 100))
    : 1.2
  writeStringStorage(LINE_HEIGHT_KEY, String(clamped))
  notifyTermSettings()
  return clamped
}

export function scrollbackGet(): number {
  const fallback = isTouch ? 2500 : 10000
  const raw = readStringStorage(SCROLLBACK_KEY)
  if (raw === null) return fallback
  const n = parseInt(raw, 10)
  if (!Number.isFinite(n)) return fallback
  return Math.max(1000, Math.min(50000, n))
}

export function scrollbackSet(v: number): number {
  const clamped = Number.isFinite(v)
    ? Math.max(1000, Math.min(50000, Math.round(v)))
    : 10000
  writeStringStorage(SCROLLBACK_KEY, String(clamped))
  notifyTermSettings()
  return clamped
}

// --- New Session Defaults ----------------------------------------------------------------

export function defaultCwdGet(): string {
  const raw = readStringStorage(DEFAULT_CWD_KEY)
  if (raw === null) return '~'
  const clean = raw.trim()
  return clean || '~'
}

export function defaultCwdSet(v: string): string {
  const clean = (v || '').trim() || '~'
  writeStringStorage(DEFAULT_CWD_KEY, clean)
  notifyTermSettings()
  return clean
}

export function defaultNodeIpGet(): string {
  return (readStringStorage(DEFAULT_NODE_IP_KEY) || '').trim()
}

export function defaultNodeIpSet(v: string): string {
  const clean = (v || '').trim()
  writeStringStorage(DEFAULT_NODE_IP_KEY, clean)
  notifyTermSettings()
  return clean
}

// --- UI Appearance Preferences -----------------------------------------------------------

export type IconColorMode = 'colored' | 'monochrome'

export function iconColorModeGet(): IconColorMode {
  const v = readStringStorage(ICON_COLOR_MODE_KEY)
  return v === 'monochrome' ? 'monochrome' : 'colored'
}

export function iconColorModeSet(v: IconColorMode): IconColorMode {
  const clean: IconColorMode = v === 'monochrome' ? 'monochrome' : 'colored'
  writeStringStorage(ICON_COLOR_MODE_KEY, clean)
  notifyTermSettings()
  return clean
}

export type AutoTitleMode = 'auto' | 'prompt' | 'cwd' | 'off'

export function autoTitleModeGet(): AutoTitleMode {
  const v = readStringStorage(AUTO_TITLE_MODE_KEY)
  if (v === 'auto' || v === 'prompt' || v === 'cwd' || v === 'off') return v
  return 'auto'
}

export function autoTitleModeSet(v: AutoTitleMode): AutoTitleMode {
  const clean: AutoTitleMode =
    v === 'prompt' || v === 'cwd' || v === 'off' || v === 'auto' ? v : 'auto'
  writeStringStorage(AUTO_TITLE_MODE_KEY, clean)
  notifyTermSettings()
  return clean
}

export function useAutoTitleMode(): AutoTitleMode {
  return useSyncExternalStore(subscribeTermSettings, autoTitleModeGet, autoTitleModeGet)
}

// --- Renderer & GPU Fallback -------------------------------------------------------------

export type Renderer = 'auto' | 'dom' | 'webgl'

export function rendererGet(): Renderer {
  const v = readStringStorage(RENDERER_KEY)
  if (v === 'dom' || v === 'webgl' || v === 'auto') return v
  return 'auto'
}

export function rendererSet(mode: Renderer): Renderer {
  const clean: Renderer = mode === 'dom' || mode === 'webgl' || mode === 'auto' ? mode : 'auto'
  writeStringStorage(RENDERER_KEY, clean)
  if (clean !== 'dom') {
    webglContextLost = false
    setBackdropBlurDisabled(false)
  }
  notifyTermSettings()
  return clean
}

// Track runtime WebGL2 context loss / software fallback (REX-33).
let webglContextLost = false
let cachedWebgl2Supported: boolean | null = null

function probeWebgl2Support(): boolean {
  if (cachedWebgl2Supported !== null) return cachedWebgl2Supported
  if (typeof document === 'undefined') {
    cachedWebgl2Supported = false
    return false
  }
  try {
    const canvas = document.createElement('canvas')
    const gl = canvas.getContext('webgl2', {
      failIfMajorPerformanceCaveat: true,
      antialias: false,
      depth: false,
      stencil: false,
    })
    if (!gl) {
      cachedWebgl2Supported = false
      return false
    }
    const ext = gl.getExtension('WEBGL_lose_context')
    ext?.loseContext()
    cachedWebgl2Supported = true
    return true
  } catch {
    cachedWebgl2Supported = false
    return false
  }
}

function setBackdropBlurDisabled(disabled: boolean): void {
  if (typeof document === 'undefined') return
  try {
    document.documentElement.classList.toggle('kore-no-backdrop-blur', disabled)
    document.documentElement.dataset.koreGpuFallback = disabled ? '1' : '0'
  } catch {
    /* ignore */
  }
}

export function markWebglContextLost(): void {
  webglContextLost = true
  setBackdropBlurDisabled(true)
  notifyTermSettings()
}

export function isWebglFallbackActive(): boolean {
  return webglContextLost
}

export function wantsWebgl(mode: Renderer = rendererGet()): boolean {
  if (mode === 'dom') return false
  if (webglContextLost) return false
  if (mode === 'webgl') return true
  const supported = probeWebgl2Support()
  if (!supported) {
    setBackdropBlurDisabled(true)
    return false
  }
  return true
}

// --- Mouse Mode --------------------------------------------------------------------------

export type MouseMode = 'select' | 'native'

export function mouseModeGet(): MouseMode {
  const v = readStringStorage(MOUSE_KEY)
  if (v === 'native' || v === 'select') return v
  return 'native'
}

export function mouseModeSet(m: MouseMode): MouseMode {
  const clean: MouseMode = m === 'select' ? 'select' : 'native'
  writeStringStorage(MOUSE_KEY, clean)
  notifyTermSettings()
  return clean
}

// --- §6.5 Theme, Contrast & Cursor Settings ----------------------------------------------

export function themeIdGet(): string {
  return readStringStorage(THEME_ID_KEY) || 'auto'
}

export function themeIdSet(id: string): string {
  const clean = (id || 'auto').trim() || 'auto'
  writeStringStorage(THEME_ID_KEY, clean)
  syncTermCssVarsFromTheme(clean)
  notifyThemeIdChange(clean)
  notifyTermSettings()
  return clean
}

export function forceThemePaletteGet(): boolean {
  return readStringStorage(FORCE_PALETTE_KEY) === '1'
}

export function forceThemePaletteSet(on: boolean): boolean {
  writeStringStorage(FORCE_PALETTE_KEY, on ? '1' : '0')
  notifyTermSettings()
  return !!on
}

export function minContrastGet(): number {
  const raw = readStringStorage(MIN_CONTRAST_KEY)
  if (raw === null) return 4.5
  const n = parseFloat(raw)
  if (!Number.isFinite(n)) return 4.5
  return Math.max(1, Math.min(21, Math.round(n * 10) / 10))
}

export function minContrastSet(ratio: number): number {
  const clamped = Number.isFinite(ratio)
    ? Math.max(1, Math.min(21, Math.round(ratio * 10) / 10))
    : 4.5
  writeStringStorage(MIN_CONTRAST_KEY, String(clamped))
  syncTermCssVarsFromTheme(themeIdGet(), undefined, clamped)
  notifyTermSettings()
  return clamped
}

export type CursorStyle = 'block' | 'bar' | 'underline'

export function cursorStyleGet(): CursorStyle {
  const v = readStringStorage(CURSOR_STYLE_KEY)
  if (v === 'block' || v === 'bar' || v === 'underline') return v
  return 'block'
}

export function cursorStyleSet(v: CursorStyle): CursorStyle {
  const clean: CursorStyle = v === 'bar' || v === 'underline' ? v : 'block'
  writeStringStorage(CURSOR_STYLE_KEY, clean)
  notifyTermSettings()
  return clean
}

export function cursorBlinkGet(): boolean {
  return readStringStorage(CURSOR_BLINK_KEY) === '1'
}

export function cursorBlinkSet(v: boolean): boolean {
  writeStringStorage(CURSOR_BLINK_KEY, v ? '1' : '0')
  notifyTermSettings()
  return !!v
}

export type CursorShaderMode = 'off' | 'warp' | 'sweep' | 'comet' | 'blaze' | 'gradient'

export const CURSOR_SHADER_MODES: readonly CursorShaderMode[] = [
  'off',
  'warp',
  'sweep',
  'comet',
  'blaze',
  'gradient',
]

const CURSOR_SHADERS = new Set<CursorShaderMode>(CURSOR_SHADER_MODES)

export function cursorShaderGet(): CursorShaderMode {
  const v = readStringStorage(CURSOR_SHADER_KEY) as CursorShaderMode | null
  if (v && CURSOR_SHADERS.has(v)) return v
  return 'off'
}

export function cursorShaderSet(mode: CursorShaderMode): CursorShaderMode {
  const clean: CursorShaderMode = CURSOR_SHADERS.has(mode) ? mode : 'off'
  writeStringStorage(CURSOR_SHADER_KEY, clean)
  notifyTermSettings()
  return clean
}

export function cursorThicknessGet(): number {
  const raw = readStringStorage(CURSOR_THICKNESS_KEY)
  const n = raw ? parseFloat(raw) : 2
  if (!Number.isFinite(n)) return 2
  return Math.max(0.5, Math.min(3, Math.round(n * 2) / 2))
}

export function cursorThicknessSet(px: number): number {
  const clamped = Number.isFinite(px) ? Math.max(0.5, Math.min(3, Math.round(px * 2) / 2)) : 2
  writeStringStorage(CURSOR_THICKNESS_KEY, String(clamped))
  notifyTermSettings()
  return clamped
}

export function cursorRoundedGet(): boolean {
  const raw = readStringStorage(CURSOR_ROUNDED_KEY)
  return raw === null ? true : raw === '1'
}

export function cursorRoundedSet(on: boolean): boolean {
  writeStringStorage(CURSOR_ROUNDED_KEY, on ? '1' : '0')
  notifyTermSettings()
  return !!on
}

export function copySheenGet(): boolean {
  const raw = readStringStorage(COPY_SHEEN_KEY)
  return raw === null ? true : raw === '1'
}

export function copySheenSet(on: boolean): boolean {
  writeStringStorage(COPY_SHEEN_KEY, on ? '1' : '0')
  notifyTermSettings()
  return !!on
}

export function predictiveEchoGet(): boolean {
  return readStringStorage(PREDICTIVE_ECHO_KEY) === '1'
}

export function predictiveEchoSet(on: boolean): boolean {
  writeStringStorage(PREDICTIVE_ECHO_KEY, on ? '1' : '0')
  notifyTermSettings()
  return !!on
}

export function undoableForSecsGet(): number {
  const raw = readStringStorage(UNDOABLE_SECS_KEY)
  if (raw === null) return 60
  const n = parseInt(raw, 10)
  if (!Number.isFinite(n)) return 60
  return Math.max(0, Math.min(300, n))
}

export function undoableForSecsSet(secs: number): number {
  const clamped = Number.isFinite(secs) ? Math.max(0, Math.min(300, Math.round(secs))) : 60
  writeStringStorage(UNDOABLE_SECS_KEY, String(clamped))
  notifyTermSettings()
  return clamped
}

export function soundVolumeGet(): number {
  const raw = readStringStorage(SOUND_VOLUME_KEY)
  if (raw === null) return 0.6
  const n = parseFloat(raw)
  if (!Number.isFinite(n)) return 0.6
  return Math.max(0, Math.min(1, Math.round(n * 100) / 100))
}

export function soundVolumeSet(vol: number): number {
  const clamped = Number.isFinite(vol) ? Math.max(0, Math.min(1, Math.round(vol * 100) / 100)) : 0.6
  writeStringStorage(SOUND_VOLUME_KEY, String(clamped))
  notifyTermSettings()
  return clamped
}

// --- OSC 52 Clipboard Security Policies (REX-38 / Sec H-5) -------------------------------

export type Osc52WritePolicy = 'ask' | 'allow' | 'deny'
export type Osc52ReadPolicy = 'deny' | 'ask'
export type Osc52Policy = Osc52WritePolicy

export function osc52WritePolicyGet(): Osc52WritePolicy {
  const v = readStringStorage(OSC52_WRITE_POLICY_KEY)
  if (v === 'ask' || v === 'allow' || v === 'deny') return v
  const legacy = readStringStorage(OSC52_POLICY_KEY)
  if (legacy === 'ask' || legacy === 'allow' || legacy === 'deny') return legacy
  return 'ask'
}

export function osc52WritePolicySet(policy: Osc52WritePolicy): Osc52WritePolicy {
  const safe: Osc52WritePolicy =
    policy === 'allow' || policy === 'deny' || policy === 'ask' ? policy : 'ask'
  writeStringStorage(OSC52_WRITE_POLICY_KEY, safe)
  notifyTermSettings()
  return safe
}

export function osc52ReadPolicyGet(): Osc52ReadPolicy {
  const v = readStringStorage(OSC52_READ_POLICY_KEY)
  if (v === 'ask' || v === 'deny') return v
  return 'deny'
}

export function osc52ReadPolicySet(policy: Osc52ReadPolicy): Osc52ReadPolicy {
  const safe: Osc52ReadPolicy = policy === 'ask' ? 'ask' : 'deny'
  writeStringStorage(OSC52_READ_POLICY_KEY, safe)
  notifyTermSettings()
  return safe
}

export function osc52PolicyReset(): void {
  writeStringStorage(OSC52_WRITE_POLICY_KEY, 'ask')
  writeStringStorage(OSC52_READ_POLICY_KEY, 'deny')
  removeStringStorage(OSC52_POLICY_KEY)
  notifyTermSettings()
}

export const osc52ResetAll = osc52PolicyReset

export function osc52PolicyGet(): Osc52Policy {
  return osc52WritePolicyGet()
}

export function osc52PolicySet(policy: Osc52Policy): Osc52Policy {
  return osc52WritePolicySet(policy)
}

// Keep custom theme deletions consistent with the active themeId and reactive listeners.
onCustomThemesChange(() => {
  const currentId = themeIdGet()
  if (currentId !== 'auto' && !listAllThemes().some((t) => t.id === currentId)) {
    themeIdSet('auto')
    return
  }
  syncTermCssVarsFromTheme(currentId)
  notifyThemeIdChange(currentId)
  notifyTermSettings()
})

// Keep --term-bg / --term-fg / data-term-appearance synchronized on boot and on html.dark toggles.
if (typeof document !== 'undefined') {
  syncTermCssVarsFromTheme(themeIdGet())
  let lastDark = document.documentElement.classList.contains('dark')
  if (typeof MutationObserver !== 'undefined') {
    const obs = new MutationObserver(() => {
      const nextDark = document.documentElement.classList.contains('dark')
      if (nextDark !== lastDark) {
        lastDark = nextDark
        const id = themeIdGet()
        syncTermCssVarsFromTheme(id)
        notifyThemeIdChange(id)
        notifyTermSettings()
      }
    })
    obs.observe(document.documentElement, { attributes: true, attributeFilter: ['class'] })
  }
}
