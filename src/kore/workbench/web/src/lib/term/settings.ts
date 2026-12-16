// Terminal settings & preferences (REX-33, REX-40, docs/rex-wire-contract.md §6.5).
// Preserves all legacy localStorage keys so existing user prefs carry over cleanly.
import { syncTermCssVarsFromTheme } from './themes'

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

const FONT_MIN = 8
const FONT_MAX = 24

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

function readStorage(key: string): string | null {
  try {
    return localStorage.getItem(key)
  } catch {
    return null
  }
}

function writeStorage(key: string, value: string): void {
  try {
    localStorage.setItem(key, value)
  } catch {
    /* ignore */
  }
}

function removeStorage(key: string): void {
  try {
    localStorage.removeItem(key)
  } catch {
    /* ignore */
  }
}

export function fontGet(): number {
  const raw = readStorage(FONT_KEY) || ''
  const f = parseFloat(raw)
  return Number.isFinite(f)
    ? Math.max(FONT_MIN, Math.min(FONT_MAX, Math.round(f)))
    : isTouch
      ? 13
      : 12
}

export function fontSet(px: number): number {
  const want = Math.max(FONT_MIN, Math.min(FONT_MAX, Math.round(px)))
  writeStorage(FONT_KEY, String(want))
  return want
}

export type Renderer = 'auto' | 'dom' | 'webgl'

export function rendererGet(): Renderer {
  const v = readStorage(RENDERER_KEY)
  if (v === 'dom' || v === 'webgl' || v === 'auto') return v
  return 'auto'
}

export function rendererSet(mode: Renderer): Renderer {
  writeStorage(RENDERER_KEY, mode)
  if (mode !== 'dom') {
    webglContextLost = false
    setBackdropBlurDisabled(false)
  }
  return mode
}

// Track runtime WebGL2 context loss / software fallback (REX-33).
// When WebGL is unavailable or context is lost, automatically switch to software rendering
// and disable expensive backdrop-blur styles to keep frames steady.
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
}

export function isWebglFallbackActive(): boolean {
  return webglContextLost
}

// REX-33: HiDPI GPU rendering fix.
// No longer unconditionally disables WebGL on dpr >= 2 Retina/4K displays.
// Uses WebGL2 with proper DPR handling and automatically falls back to DOM + disables
// backdrop-blur if GPU is unavailable or WebGL context is lost.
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

export type MouseMode = 'select' | 'native'

export function mouseModeGet(): MouseMode {
  const v = readStorage(MOUSE_KEY)
  if (v === 'native' || v === 'select') return v
  // REX-38: native TUI mouse by default + Shift-hold bypass for browser text selection.
  return 'native'
}

export function mouseModeSet(m: MouseMode): MouseMode {
  writeStorage(MOUSE_KEY, m)
  return m
}

// --- §6.5 Extended Terminal Settings -----------------------------------------------------

export function themeIdGet(): string {
  return readStorage(THEME_ID_KEY) || 'auto'
}

export function themeIdSet(id: string): string {
  const clean = (id || 'auto').trim() || 'auto'
  writeStorage(THEME_ID_KEY, clean)
  syncTermCssVarsFromTheme(clean)
  return clean
}

export function forceThemePaletteGet(): boolean {
  return readStorage(FORCE_PALETTE_KEY) === '1'
}

export function forceThemePaletteSet(on: boolean): boolean {
  writeStorage(FORCE_PALETTE_KEY, on ? '1' : '0')
  return !!on
}

export function minContrastGet(): number {
  const raw = readStorage(MIN_CONTRAST_KEY)
  if (raw === null) return 4.5
  const n = parseFloat(raw)
  if (!Number.isFinite(n)) return 4.5
  return Math.max(1, Math.min(21, Math.round(n * 10) / 10))
}

export function minContrastSet(ratio: number): number {
  const clamped = Number.isFinite(ratio)
    ? Math.max(1, Math.min(21, Math.round(ratio * 10) / 10))
    : 4.5
  writeStorage(MIN_CONTRAST_KEY, String(clamped))
  syncTermCssVarsFromTheme(themeIdGet(), undefined, clamped)
  return clamped
}

export type CursorShaderMode = 'off' | 'warp' | 'sweep' | 'comet' | 'blaze' | 'gradient'

const CURSOR_SHADERS = new Set<CursorShaderMode>([
  'off',
  'warp',
  'sweep',
  'comet',
  'blaze',
  'gradient',
])

export function cursorShaderGet(): CursorShaderMode {
  const v = readStorage(CURSOR_SHADER_KEY) as CursorShaderMode | null
  if (v && CURSOR_SHADERS.has(v)) return v
  return 'off'
}

export function cursorShaderSet(mode: CursorShaderMode): CursorShaderMode {
  const clean: CursorShaderMode = CURSOR_SHADERS.has(mode) ? mode : 'off'
  writeStorage(CURSOR_SHADER_KEY, clean)
  return clean
}

export function cursorThicknessGet(): number {
  const raw = readStorage(CURSOR_THICKNESS_KEY)
  const n = raw ? parseFloat(raw) : 2
  if (!Number.isFinite(n)) return 2
  return Math.max(0.5, Math.min(3, Math.round(n * 2) / 2))
}

export function cursorThicknessSet(px: number): number {
  const clamped = Number.isFinite(px) ? Math.max(0.5, Math.min(3, Math.round(px * 2) / 2)) : 2
  writeStorage(CURSOR_THICKNESS_KEY, String(clamped))
  return clamped
}

export function cursorRoundedGet(): boolean {
  const raw = readStorage(CURSOR_ROUNDED_KEY)
  return raw === null ? true : raw === '1'
}

export function cursorRoundedSet(on: boolean): boolean {
  writeStorage(CURSOR_ROUNDED_KEY, on ? '1' : '0')
  return !!on
}

export function copySheenGet(): boolean {
  const raw = readStorage(COPY_SHEEN_KEY)
  return raw === null ? true : raw === '1'
}

export function copySheenSet(on: boolean): boolean {
  writeStorage(COPY_SHEEN_KEY, on ? '1' : '0')
  return !!on
}

export function predictiveEchoGet(): boolean {
  return readStorage(PREDICTIVE_ECHO_KEY) === '1'
}

export function predictiveEchoSet(on: boolean): boolean {
  writeStorage(PREDICTIVE_ECHO_KEY, on ? '1' : '0')
  return !!on
}

export function undoableForSecsGet(): number {
  const raw = readStorage(UNDOABLE_SECS_KEY)
  if (raw === null) return 60
  const n = parseInt(raw, 10)
  if (!Number.isFinite(n)) return 60
  return Math.max(0, Math.min(300, n))
}

export function undoableForSecsSet(secs: number): number {
  const clamped = Number.isFinite(secs) ? Math.max(0, Math.min(300, Math.round(secs))) : 60
  writeStorage(UNDOABLE_SECS_KEY, String(clamped))
  return clamped
}

export function soundVolumeGet(): number {
  const raw = readStorage(SOUND_VOLUME_KEY)
  if (raw === null) return 0.6
  const n = parseFloat(raw)
  if (!Number.isFinite(n)) return 0.6
  return Math.max(0, Math.min(1, Math.round(n * 100) / 100))
}

export function soundVolumeSet(vol: number): number {
  const clamped = Number.isFinite(vol) ? Math.max(0, Math.min(1, Math.round(vol * 100) / 100)) : 0.6
  writeStorage(SOUND_VOLUME_KEY, String(clamped))
  return clamped
}

export type Osc52WritePolicy = 'ask' | 'allow' | 'deny'
export type Osc52ReadPolicy = 'deny' | 'ask'
export type Osc52Policy = Osc52WritePolicy

// REX-38 / Sec H-5: Independent write vs read OSC 52 clipboard policies.
// Clicking "Always Allow" on a clipboard write MUST NEVER authorize OSC 52;c;? clipboard reads.
export function osc52WritePolicyGet(): Osc52WritePolicy {
  const v = readStorage(OSC52_WRITE_POLICY_KEY)
  if (v === 'ask' || v === 'allow' || v === 'deny') return v
  // One-way legacy migration for write policy only
  const legacy = readStorage(OSC52_POLICY_KEY)
  if (legacy === 'ask' || legacy === 'allow' || legacy === 'deny') return legacy
  return 'ask'
}

export function osc52WritePolicySet(policy: Osc52WritePolicy): Osc52WritePolicy {
  const safe: Osc52WritePolicy =
    policy === 'allow' || policy === 'deny' || policy === 'ask' ? policy : 'ask'
  writeStorage(OSC52_WRITE_POLICY_KEY, safe)
  return safe
}

// Read policy NEVER supports sticky 'allow' (default fail-safe: 'deny').
export function osc52ReadPolicyGet(): Osc52ReadPolicy {
  const v = readStorage(OSC52_READ_POLICY_KEY)
  if (v === 'ask' || v === 'deny') return v
  return 'deny'
}

export function osc52ReadPolicySet(policy: Osc52ReadPolicy): Osc52ReadPolicy {
  const safe: Osc52ReadPolicy = policy === 'ask' ? 'ask' : 'deny'
  writeStorage(OSC52_READ_POLICY_KEY, safe)
  return safe
}

export function osc52PolicyReset(): void {
  writeStorage(OSC52_WRITE_POLICY_KEY, 'ask')
  writeStorage(OSC52_READ_POLICY_KEY, 'deny')
  removeStorage(OSC52_POLICY_KEY)
}

// Legacy aliases routed strictly to write policy for backward compatibility
export function osc52PolicyGet(): Osc52Policy {
  return osc52WritePolicyGet()
}

export function osc52PolicySet(policy: Osc52Policy): Osc52Policy {
  return osc52WritePolicySet(policy)
}
