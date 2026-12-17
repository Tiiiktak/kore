// Authentic Official Brand SVG Logo Renderer (`BrandIcon` + `ProgramIcon`)
// powered by 126 zero-monogram verified official SVGs (240+ CLI/agent/tool aliases)
// plus deterministic SVG ProgressPie helper for Activity Mode & Sidebar indicators.

import { type CSSProperties, useId, useSyncExternalStore } from 'react'
import { Bot, Container, Cpu, Terminal } from 'lucide-react'
import {
  HEAVY_FALLBACK_BRANDS,
  OFFICIAL_SVG_COUNT,
  OFFICIAL_SVGS,
  PROGRAM_TO_ICON_ID,
  lookupOfficialSvgId,
  normalizeProgramToken,
  type OfficialSvgPath,
  type OfficialSvgSpec,
} from '@/lib/icons/official-svgs'
import { iconColorModeGet, subscribeTermSettings } from '@/lib/term/settings'
import { cn } from '@/lib/utils'

function useGlobalIconColored(): boolean {
  const mode = useSyncExternalStore(
    subscribeTermSettings,
    iconColorModeGet,
    iconColorModeGet,
  )
  return mode !== 'monochrome'
}

export interface ProgramBadgeMeta {
  iconId: string | null
  color: string
  lightColor: string
  bg: string
  lightBg: string
  label: string
  monochromeAdaptive: boolean
  fallbackKind?: 'terminal' | 'container' | 'cpu' | 'bot'
}

export const PROGRAM_ICON_COUNT =
  OFFICIAL_SVG_COUNT + Object.keys(HEAVY_FALLBACK_BRANDS).length

export const PROGRAM_ALIAS_COUNT =
  Object.keys(PROGRAM_TO_ICON_ID).length + Object.keys(HEAVY_FALLBACK_BRANDS).length

const LIGHT_SURFACE_LUM = 0.807 // #e6e8ec (sidebar active / tinted badge worst-case light bg)
const DARK_SURFACE_LUM = 0.015 // #1f1f24 (sidebar active dark bg)
const lightInkCache = new Map<string, string>()
const darkInkCache = new Map<string, string>()

function parseHexRgb(hex: string): [number, number, number] | null {
  const s = hex.trim().replace(/^#/, '')
  if (s.length === 3) {
    return [
      parseInt(s[0] + s[0], 16),
      parseInt(s[1] + s[1], 16),
      parseInt(s[2] + s[2], 16),
    ]
  }
  if (s.length === 6) {
    return [
      parseInt(s.slice(0, 2), 16),
      parseInt(s.slice(2, 4), 16),
      parseInt(s.slice(4, 6), 16),
    ]
  }
  return null
}

function toHexRgb(r: number, g: number, b: number): string {
  const c = (n: number) => Math.max(0, Math.min(255, Math.round(n))).toString(16).padStart(2, '0')
  return `#${c(r)}${c(g)}${c(b)}`
}

function rgbLuminance(r: number, g: number, b: number): number {
  const lin = (v: number) => {
    const s = v / 255
    return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4
  }
  return 0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
}

function wcagContrast(l1: number, l2: number): number {
  const hi = Math.max(l1, l2)
  const lo = Math.min(l1, l2)
  return (hi + 0.05) / (lo + 0.05)
}

/** Auto-darken pale/yellow/cyan brand accents for Light Mode so 100% of icons pass >= 4.5:1 on #f3f4f6 & #e6e8ec. */
export function resolveLightProgramInk(hex: string): string {
  const cached = lightInkCache.get(hex)
  if (cached) return cached
  const rgb = parseHexRgb(hex)
  if (!rgb) return '#3f3f46'
  const [r, g, b] = rgb
  if (wcagContrast(rgbLuminance(r, g, b), LIGHT_SURFACE_LUM) >= 4.5) {
    lightInkCache.set(hex, hex)
    return hex
  }
  let lo = 0
  let hi = 1
  for (let i = 0; i < 16; i++) {
    const mid = (lo + hi) / 2
    const lum = rgbLuminance(r * mid, g * mid, b * mid)
    if (wcagContrast(lum, LIGHT_SURFACE_LUM) >= 4.5) {
      lo = mid
    } else {
      hi = mid
    }
  }
  const out = toHexRgb(r * lo, g * lo, b * lo)
  lightInkCache.set(hex, out)
  return out
}

/** Ensure Dark Mode brand accents pass >= 4.5:1 on #111114 / #1f1f24 OLED sidebar. */
function resolveDarkProgramInk(hex: string): string {
  const cached = darkInkCache.get(hex)
  if (cached) return cached
  const rgb = parseHexRgb(hex)
  if (!rgb) return '#cbd5e1'
  const [r, g, b] = rgb
  if (wcagContrast(rgbLuminance(r, g, b), DARK_SURFACE_LUM) >= 4.5) {
    darkInkCache.set(hex, hex)
    return hex
  }
  let lo = 0
  let hi = 1
  for (let i = 0; i < 16; i++) {
    const mid = (lo + hi) / 2
    const lum = rgbLuminance(r + (255 - r) * mid, g + (255 - g) * mid, b + (255 - b) * mid)
    if (wcagContrast(lum, DARK_SURFACE_LUM) >= 4.5) {
      hi = mid
    } else {
      lo = mid
    }
  }
  const out = toHexRgb(r + (255 - r) * hi, g + (255 - g) * hi, b + (255 - b) * hi)
  darkInkCache.set(hex, out)
  return out
}

const GENERIC_AGENT_FALLBACKS = new Set(['acp', 'pi', 'muse', 'agent', 'llm'])

function makeBadgeMeta(
  iconId: string | null,
  rawColor: string,
  label: string,
  monochromeAdaptive: boolean,
  fallbackKind?: ProgramBadgeMeta['fallbackKind'],
): ProgramBadgeMeta {
  const color = monochromeAdaptive ? '#f4f4f5' : resolveDarkProgramInk(rawColor)
  const lightColor = monochromeAdaptive ? '#18181b' : resolveLightProgramInk(rawColor)
  return {
    iconId,
    color,
    lightColor,
    bg: monochromeAdaptive
      ? 'rgba(255, 255, 255, 0.08)'
      : `color-mix(in srgb, ${color} 14%, transparent)`,
    lightBg: monochromeAdaptive
      ? 'rgba(24, 24, 27, 0.065)'
      : `color-mix(in srgb, ${lightColor} 10%, transparent)`,
    label,
    monochromeAdaptive,
    fallbackKind,
  }
}

export function resolveProgramMeta(program?: string | null): ProgramBadgeMeta {
  const base = normalizeProgramToken(program)
  if (!base) {
    return makeBadgeMeta('terminal', '#64748b', 'Terminal', true, 'terminal')
  }

  const iconId = lookupOfficialSvgId(base)
  if (iconId) {
    const spec = OFFICIAL_SVGS[iconId]
    if (spec) {
      return makeBadgeMeta(iconId, spec.c, spec.n, Boolean(spec.ma))
    }
  }

  const heavy = HEAVY_FALLBACK_BRANDS[base] || HEAVY_FALLBACK_BRANDS[base.replace(/[-_]?\d+(\.\d+)*$/, '')]
  if (heavy) {
    return makeBadgeMeta(null, heavy.color, heavy.name, Boolean(heavy.ma), heavy.kind)
  }

  if (GENERIC_AGENT_FALLBACKS.has(base)) {
    return makeBadgeMeta(null, '#a855f7', base.toUpperCase(), false, 'bot')
  }

  return makeBadgeMeta(null, '#94a3b8', base, true, 'terminal')
}

function renderOfficialSvg(
  spec: OfficialSvgSpec,
  px: number,
  gradId: string,
  colored = true,
) {
  const viewBox = spec.vb || '0 0 24 24'
  const isGradient = colored && spec.cm === 'gradient' && spec.g && spec.g.length > 0
  const isMulti = colored && spec.cm === 'multi'

  return (
    <svg
      width={px}
      height={px}
      viewBox={viewBox}
      fill="none"
      aria-hidden="true"
      className="block shrink-0"
    >
      {isGradient && spec.g && (
        <defs>
          {spec.g.map((g, gi) => (
            <linearGradient
              key={gi}
              id={gi === 0 ? gradId : `${gradId}-${gi}`}
              x1={g.x1}
              y1={g.y1}
              x2={g.x2}
              y2={g.y2}
            >
              {g.stops.map((st, si) => (
                <stop key={si} offset={st.offset} stopColor={st.color} />
              ))}
            </linearGradient>
          ))}
        </defs>
      )}
      {spec.p.map((rawPath, idx) => {
        const p: OfficialSvgPath = typeof rawPath === 'string' ? { d: rawPath } : rawPath
        let fill: string
        if (!colored) {
          fill = 'currentColor'
        } else if (isGradient) {
          fill = p.fill || `url(#${gradId})`
        } else if (isMulti) {
          fill = p.fill || 'currentColor'
        } else {
          fill = 'currentColor'
        }
        return (
          <path
            key={idx}
            d={p.d}
            fill={fill}
            fillRule={p.fillRule}
            transform={p.transform}
          />
        )
      })}
      {spec.ci?.map((c, idx) => (
        <circle
          key={`c-${idx}`}
          cx={c.cx}
          cy={c.cy}
          r={c.r}
          fill="currentColor"
          transform={c.transform}
        />
      ))}
    </svg>
  )
}

function resolveBrandPx(size: number | 'xs' | 'sm' | 'md' | 'lg'): number {
  if (typeof size === 'number') return size
  switch (size) {
    case 'xs':
      return 12
    case 'sm':
      return 14
    case 'md':
      return 18
    case 'lg':
      return 22
  }
}

/**
 * Bare official brand SVG logo (no background chip). Uses React `useId()` for multi-stop
 * gradients (e.g. Gemini) so multiple instances on screen never collide, and adapts black
 * monochrome marks automatically across Dark & Light themes via `currentColor`.
 */
export function BrandIcon({
  name,
  size = 'sm',
  colored,
  className,
  title,
}: {
  name?: string | null
  size?: number | 'xs' | 'sm' | 'md' | 'lg'
  colored?: boolean
  className?: string
  title?: string
}) {
  const globalColored = useGlobalIconColored()
  const effectiveColored = colored !== undefined ? colored : globalColored
  const rawUid = useId()
  const gradId = `kore-svg-${rawUid.replace(/[^a-zA-Z0-9_-]/g, '')}`
  const meta = resolveProgramMeta(name)
  const spec = meta.iconId ? OFFICIAL_SVGS[meta.iconId] : null
  const px = resolveBrandPx(size)

  const style: CSSProperties | undefined = effectiveColored
    ? ({
        '--prog-ink-dark': meta.color,
        '--prog-ink-light': meta.lightColor,
        '--prog-bg-dark': 'transparent',
        '--prog-bg-light': 'transparent',
        boxShadow: 'none',
      } as CSSProperties)
    : undefined

  // For multi-color icons with an adaptive path (like AWS wordmark), keep text-foreground on the container
  const isMultiWithAdaptive = effectiveColored && spec?.cm === 'multi'

  return (
    <span
      title={title ?? meta.label}
      aria-hidden="true"
      style={isMultiWithAdaptive ? undefined : style}
      className={cn(
        'inline-flex shrink-0 items-center justify-center leading-none select-none',
        isMultiWithAdaptive
          ? 'text-zinc-900 dark:text-zinc-100'
          : effectiveColored
            ? 'kore-prog-icon'
            : 'text-muted-foreground',
        className,
      )}
    >
      {spec ? (
        renderOfficialSvg(spec, px, gradId, effectiveColored)
      ) : meta.fallbackKind === 'container' ? (
        <Container style={{ width: px, height: px }} className="shrink-0" strokeWidth={1.9} />
      ) : meta.fallbackKind === 'cpu' ? (
        <Cpu style={{ width: px, height: px }} className="shrink-0" strokeWidth={1.9} />
      ) : meta.fallbackKind === 'bot' ? (
        <Bot style={{ width: px, height: px }} className="shrink-0" strokeWidth={1.9} />
      ) : (
        <Terminal style={{ width: px, height: px }} className="shrink-0" strokeWidth={1.9} />
      )}
    </span>
  )
}

/**
 * Framed official brand SVG chip for sidebars, pane headers, command palette, and cards.
 * Zero hand-drawn monograms — always renders the authentic official SVG or a crisp Lucide fallback.
 */
export function ProgramIcon({
  program,
  size = 'sm',
  colored,
  className,
}: {
  program?: string | null
  size?: 'xs' | 'sm' | 'md'
  colored?: boolean
  className?: string
}) {
  const globalColored = useGlobalIconColored()
  const effectiveColored = colored !== undefined ? colored : globalColored
  const rawUid = useId()
  const gradId = `kore-prog-${rawUid.replace(/[^a-zA-Z0-9_-]/g, '')}`
  const meta = resolveProgramMeta(program)
  const spec = meta.iconId ? OFFICIAL_SVGS[meta.iconId] : null

  const dims =
    size === 'xs'
      ? 'size-[17px] rounded-[5px]'
      : size === 'md'
        ? 'size-6 rounded-[7px]'
        : 'size-[19px] rounded-[5px]'
  const svgPx = size === 'xs' ? 11.5 : size === 'md' ? 15.5 : 13

  const isMulti = spec?.cm === 'multi' || spec?.cm === 'gradient'
  const style = effectiveColored
    ? ({
        '--prog-ink-dark': isMulti ? '#f4f4f5' : meta.color,
        '--prog-ink-light': isMulti ? '#18181b' : meta.lightColor,
        '--prog-bg-dark': isMulti ? 'rgba(255, 255, 255, 0.07)' : meta.bg,
        '--prog-bg-light': isMulti ? 'rgba(24, 24, 27, 0.05)' : meta.lightBg,
      } as CSSProperties)
    : undefined

  return (
    <span
      title={meta.label}
      aria-hidden="true"
      style={style}
      className={cn(
        'inline-flex shrink-0 items-center justify-center leading-none select-none',
        dims,
        effectiveColored
          ? 'kore-prog-icon'
          : 'bg-foreground/[0.07] text-muted-foreground ring-1 ring-foreground/[0.08]',
        className,
      )}
    >
      {spec ? (
        renderOfficialSvg(spec, svgPx, gradId, effectiveColored)
      ) : meta.fallbackKind === 'container' ? (
        <Container style={{ width: svgPx, height: svgPx }} className="shrink-0" strokeWidth={2} />
      ) : meta.fallbackKind === 'cpu' ? (
        <Cpu style={{ width: svgPx, height: svgPx }} className="shrink-0" strokeWidth={2} />
      ) : meta.fallbackKind === 'bot' ? (
        <Bot style={{ width: svgPx, height: svgPx }} className="shrink-0" strokeWidth={2} />
      ) : (
        <Terminal style={{ width: svgPx, height: svgPx }} className="shrink-0" strokeWidth={2} />
      )}
    </span>
  )
}

/** Deterministic SVG Progress Pie (0..100) for OSC 7501 working/blocked progress. */
export function ProgressPie({
  progress,
  size = 14,
  color = 'var(--st-busy)',
  className,
}: {
  progress: number
  size?: number
  color?: string
  className?: string
}) {
  const pct = Math.max(0, Math.min(100, Math.round(progress)))
  const r = 5
  const c = 2 * Math.PI * r
  const offset = c * (1 - pct / 100)
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 14 14"
      className={cn('shrink-0', className)}
      aria-label={`进度 ${pct}%`}
      role="img"
    >
      <circle
        cx="7"
        cy="7"
        r={r}
        fill="none"
        stroke="currentColor"
        strokeOpacity="0.18"
        strokeWidth="2.2"
      />
      <circle
        cx="7"
        cy="7"
        r={r}
        fill="none"
        stroke={color}
        strokeWidth="2.2"
        strokeDasharray={c}
        strokeDashoffset={offset}
        strokeLinecap="round"
        transform="rotate(-90 7 7)"
      />
    </svg>
  )
}
