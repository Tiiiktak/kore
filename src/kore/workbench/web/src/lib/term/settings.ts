// Terminal font + renderer + mouse prefs, same localStorage keys as the old board so they carry over.
const FONT_KEY = 'kore.pane.font'
const RENDERER_KEY = 'kore.pane.renderer'
const MOUSE_KEY = 'kore.pane.mouse'
const FONT_MIN = 8
const FONT_MAX = 24

const isTouch = (() => {
  try {
    return matchMedia('(pointer: coarse)').matches
  } catch {
    return false
  }
})()

export function fontGet(): number {
  let raw = ''
  try {
    raw = localStorage.getItem(FONT_KEY) || ''
  } catch {
    /* ignore */
  }
  const f = parseFloat(raw)
  return Number.isFinite(f)
    ? Math.max(FONT_MIN, Math.min(FONT_MAX, Math.round(f)))
    : isTouch
      ? 13
      : 12
}

export function fontSet(px: number): number {
  const want = Math.max(FONT_MIN, Math.min(FONT_MAX, Math.round(px)))
  try {
    localStorage.setItem(FONT_KEY, String(want))
  } catch {
    /* ignore */
  }
  return want
}

export type Renderer = 'auto' | 'dom' | 'webgl'
export function rendererGet(): Renderer {
  try {
    const v = localStorage.getItem(RENDERER_KEY)
    if (v === 'dom' || v === 'webgl' || v === 'auto') return v
  } catch {
    /* ignore */
  }
  return 'auto'
}

// @xterm/addon-webgl@0.19 with @xterm/xterm@6.0 mis-scales on HiDPI/Retina (dpr >= 2)
// and blurs on fractional zoom (xterm #2662). Auto enables WebGL only on standard 1x displays
// and picks the crisp DOM renderer whenever dpr !== 1.
export function wantsWebgl(mode: Renderer = rendererGet()): boolean {
  if (mode === 'dom') return false
  if (mode === 'webgl') return true
  const dpr = typeof window !== 'undefined' ? window.devicePixelRatio || 1 : 1
  return dpr === 1
}

export type MouseMode = 'select' | 'native'
export function mouseModeGet(): MouseMode {
  try {
    const v = localStorage.getItem(MOUSE_KEY)
    if (v === 'native' || v === 'select') return v
  } catch {
    /* ignore */
  }
  return 'select'
}
export function mouseModeSet(m: MouseMode): MouseMode {
  try {
    localStorage.setItem(MOUSE_KEY, m)
  } catch {
    /* ignore */
  }
  return m
}
