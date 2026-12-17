// REX-40: Zero-re-render imperative Canvas2D cursor overlay + trail shaders
// Modes: off | warp | sweep | comet | blaze | gradient
// - Subscribes imperatively via CursorMetricChannel (ZERO React re-renders of TerminalView!)
// - Strictly honors DECTCEM (`cursorVisible`) so hidden-cursor TUIs NEVER show a phantom cursor
// - Suppresses native xterm cursor cleanly whenever custom persistent cursor is active (zero double-cursor!)
// - Computes true 2D convex hull for warp/sweep ribbons (zero leftward bowtie inversion)
// - Live matchMedia('(prefers-reduced-motion: reduce)') listener disables trails immediately
import { useEffect, useRef } from 'react'
import type { CursorMetric, CursorMetricChannel } from '@/lib/term/terminal'
import { cursorShaderGet, prefersReducedMotion, type CursorShaderMode } from '@/lib/term/settings'

export interface CursorShaderOverlayProps {
  channel?: CursorMetricChannel
  cursor?: CursorMetric | null
  mode?: CursorShaderMode
}

interface TrailPoint {
  x: number
  y: number
  w: number
  h: number
  born: number
}

interface Point2D {
  x: number
  y: number
}

const FRAME_BUDGET_MS = 1000 / 30 // 30 FPS cap for ambient trail fade (REX-33 / REX-40)
const TRAIL_TTL_MS = 220
const BLINK_INTERVAL_MS = 530

// Andrew's Monotone Chain 2D convex hull of 2 rects' 8 corners -> always a clean non-inverted ribbon
function rectPairConvexHull(
  a: { x: number; y: number; w: number; h: number },
  b: { x: number; y: number; w: number; h: number },
): Point2D[] {
  const pts: Point2D[] = [
    { x: a.x, y: a.y },
    { x: a.x + a.w, y: a.y },
    { x: a.x + a.w, y: a.y + a.h },
    { x: a.x, y: a.y + a.h },
    { x: b.x, y: b.y },
    { x: b.x + b.w, y: b.y },
    { x: b.x + b.w, y: b.y + b.h },
    { x: b.x, y: b.y + b.h },
  ]
  pts.sort((p1, p2) => (p1.x !== p2.x ? p1.x - p2.x : p1.y - p2.y))
  const cross = (o: Point2D, p1: Point2D, p2: Point2D) =>
    (p1.x - o.x) * (p2.y - o.y) - (p1.y - o.y) * (p2.x - o.x)

  const lower: Point2D[] = []
  for (const p of pts) {
    while (lower.length >= 2 && cross(lower[lower.length - 2], lower[lower.length - 1], p) <= 0) {
      lower.pop()
    }
    lower.push(p)
  }
  const upper: Point2D[] = []
  for (let i = pts.length - 1; i >= 0; i--) {
    const p = pts[i]
    while (upper.length >= 2 && cross(upper[upper.length - 2], upper[upper.length - 1], p) <= 0) {
      upper.pop()
    }
    upper.push(p)
  }
  lower.pop()
  upper.pop()
  return lower.concat(upper)
}

export function CursorShaderOverlay({ channel, cursor, mode }: CursorShaderOverlayProps) {
  const canvasRef = useRef<HTMLCanvasElement>(null)
  const targetRef = useRef<CursorMetric | null>(null)
  const currentRef = useRef<{ x: number; y: number; w: number; h: number } | null>(null)
  const trailRef = useRef<TrailPoint[]>([])
  const rafRef = useRef<number>(0)
  const lastDrawRef = useRef<number>(0)
  const reducedRef = useRef<boolean>(prefersReducedMotion())
  const blinkVisibleRef = useRef<boolean>(true)
  const blinkTimerRef = useRef<ReturnType<typeof setInterval> | 0>(0)
  const modeOverrideRef = useRef<CursorShaderMode | undefined>(mode)
  const pushMetricRef = useRef<(next: CursorMetric | null) => void>(() => {})

  useEffect(() => {
    modeOverrideRef.current = mode
  }, [mode])

  useEffect(() => {
    const clearCanvas = () => {
      const c = canvasRef.current
      if (!c) return
      const ctx = c.getContext('2d')
      ctx?.clearRect(0, 0, c.width, c.height)
    }

    const stopBlinkTimer = () => {
      if (blinkTimerRef.current) {
        clearInterval(blinkTimerRef.current)
        blinkTimerRef.current = 0
      }
      blinkVisibleRef.current = true
    }

    const syncBlinkTimer = (shouldBlink: boolean, resetPhase = false) => {
      if (!shouldBlink) {
        stopBlinkTimer()
        return
      }
      if (resetPhase && blinkTimerRef.current) {
        clearInterval(blinkTimerRef.current)
        blinkTimerRef.current = 0
      }
      if (resetPhase) {
        blinkVisibleRef.current = true
      }
      if (!blinkTimerRef.current) {
        blinkTimerRef.current = setInterval(() => {
          blinkVisibleRef.current = !blinkVisibleRef.current
          if (!rafRef.current) {
            rafRef.current = requestAnimationFrame((ts) => drawFrame(ts, true))
          }
        }, BLINK_INTERVAL_MS)
      }
    }

    const syncNativeCursorSuppression = (suppress: boolean) => {
      const parent = canvasRef.current?.parentElement
      if (!parent) return
      const host = parent.querySelector('.tw-host') as HTMLElement | null
      if (host) {
        host.dataset.customCursor = suppress ? 'true' : 'false'
      }
    }

    const drawFrame = (now: number, immediate = false) => {
      rafRef.current = 0
      const canvas = canvasRef.current
      const target = targetRef.current
      if (!canvas) return
      const hasCustomCursor = Boolean(target && (target.thickness !== 2 || target.rounded))
      syncNativeCursorSuppression(hasCustomCursor)

      if (!target || !target.visible || target.cursorVisible === false) {
        trailRef.current = []
        clearCanvas()
        return
      }

      const activeMode = modeOverrideRef.current ?? target.shader ?? cursorShaderGet()
      const trailEnabled = activeMode !== 'off' && !reducedRef.current

      if (!trailEnabled && !hasCustomCursor) {
        trailRef.current = []
        clearCanvas()
        return
      }

      // Cap ambient animation frame rate to 30 FPS (skip budget check for immediate static paint)
      if (!immediate && now - lastDrawRef.current < FRAME_BUDGET_MS) {
        rafRef.current = requestAnimationFrame((ts) => drawFrame(ts))
        return
      }
      lastDrawRef.current = now

      const parent = canvas.parentElement
      if (!parent) return
      const dpr = Math.min(window.devicePixelRatio || 1, 3)
      const cw = Math.max(1, Math.floor(parent.clientWidth))
      const ch = Math.max(1, Math.floor(parent.clientHeight))
      const wantW = Math.floor(cw * dpr)
      const wantH = Math.floor(ch * dpr)
      if (canvas.width !== wantW || canvas.height !== wantH) {
        canvas.width = wantW
        canvas.height = wantH
      }

      const ctx = canvas.getContext('2d')
      if (!ctx) return
      ctx.save()
      ctx.scale(dpr, dpr)
      ctx.clearRect(0, 0, cw, ch)

      const cur = currentRef.current ?? {
        x: target.x,
        y: target.y,
        w: target.width,
        h: target.height,
      }
      let dx = target.x - cur.x
      let dy = target.y - cur.y
      if (trailEnabled) {
        cur.x += dx * 0.42
        cur.y += dy * 0.42
        dx = target.x - cur.x
        dy = target.y - cur.y
      } else {
        cur.x = target.x
        cur.y = target.y
        dx = 0
        dy = 0
      }
      cur.w = target.width
      cur.h = target.height
      currentRef.current = cur

      // Prune expired trail points
      const alive: TrailPoint[] = []
      if (trailEnabled) {
        for (const pt of trailRef.current) {
          if (now - pt.born < TRAIL_TTL_MS) alive.push(pt)
        }
      }
      trailRef.current = alive

      const color = target.color || '#ffcb6b'
      const thickness = Math.max(0.5, Math.min(3, target.thickness))
      const radius = target.rounded ? Math.min(3.5, Math.max(2, thickness + 0.5)) : 0

      // 1. Optional shader trail while moving
      if (trailEnabled && alive.length > 0) {
        if (activeMode === 'warp' || activeMode === 'sweep') {
          const tail = alive[0]
          const age = Math.min(1, (now - tail.born) / TRAIL_TTL_MS)
          const alpha = (1 - age) * (activeMode === 'warp' ? 0.34 : 0.28)
          const grad = ctx.createLinearGradient(
            tail.x + tail.w / 2,
            tail.y + tail.h / 2,
            cur.x + cur.w / 2,
            cur.y + cur.h / 2,
          )
          grad.addColorStop(0, 'rgba(255,255,255,0)')
          grad.addColorStop(1, color)
          const hull = rectPairConvexHull(tail, cur)
          if (hull.length >= 3) {
            ctx.globalAlpha = alpha
            ctx.fillStyle = grad
            ctx.beginPath()
            ctx.moveTo(hull[0].x, hull[0].y)
            for (let i = 1; i < hull.length; i++) {
              ctx.lineTo(hull[i].x, hull[i].y)
            }
            ctx.closePath()
            ctx.fill()
          }
        } else if (activeMode === 'comet' || activeMode === 'blaze' || activeMode === 'gradient') {
          for (let i = 0; i < alive.length; i++) {
            const pt = alive[i]
            const age = Math.min(1, (now - pt.born) / TRAIL_TTL_MS)
            const t = 1 - age
            ctx.globalAlpha = t * 0.32
            if (activeMode === 'blaze') {
              ctx.fillStyle = age < 0.4 ? '#fbbf24' : '#f97316'
            } else if (activeMode === 'gradient') {
              const hue = (200 + i * 18) % 360
              ctx.fillStyle = `hsl(${hue}, 90%, 68%)`
            } else {
              ctx.fillStyle = color
            }
            const scale = activeMode === 'comet' ? 0.4 + 0.6 * t : 0.7 + 0.3 * t
            const w = pt.w * scale
            const h = pt.h * scale
            const ox = pt.x + (pt.w - w) / 2
            const oy = pt.y + (pt.h - h) / 2
            drawRoundedRect(ctx, ox, oy, w, h, radius)
            ctx.fill()
          }
        }
      }

      // 2. Persistent crisp cursor head whenever custom thickness/rounded is active (even idle & shader='off'!)
      //    or while a shader trail is active. Honors `style` ('block' | 'bar' | 'underline') and 530ms blink.
      const blinkActive = Boolean(target.blink && !reducedRef.current)
      const headVisible = !blinkActive || blinkVisibleRef.current
      if (headVisible && (hasCustomCursor || (trailEnabled && alive.length > 0))) {
        const style = target.style || 'block'
        const alpha = hasCustomCursor ? 0.92 : 0.55
        if (style === 'bar') {
          const barW = Math.max(1, Math.min(cur.w, thickness))
          const barR = target.rounded ? Math.min(radius, barW / 2) : 0
          ctx.globalAlpha = alpha
          ctx.fillStyle = color
          drawRoundedRect(ctx, cur.x, cur.y, barW, Math.max(1, cur.h), barR)
          ctx.fill()
        } else if (style === 'underline') {
          const ulH = Math.max(1, Math.min(cur.h, thickness))
          const ulR = target.rounded ? Math.min(radius, ulH / 2) : 0
          ctx.globalAlpha = alpha
          ctx.fillStyle = color
          drawRoundedRect(ctx, cur.x, cur.y + cur.h - ulH, Math.max(1, cur.w), ulH, ulR)
          ctx.fill()
        } else {
          const inset = Math.min(thickness / 2, cur.w / 4, cur.h / 4)
          ctx.globalAlpha = alpha
          ctx.strokeStyle = color
          ctx.lineWidth = thickness
          drawRoundedRect(
            ctx,
            cur.x + inset,
            cur.y + inset,
            Math.max(1, cur.w - inset * 2),
            Math.max(1, cur.h - inset * 2),
            radius,
          )
          ctx.stroke()
        }
      }

      ctx.restore()

      const stillMoving =
        trailEnabled && (Math.abs(dx) > 0.35 || Math.abs(dy) > 0.35 || trailRef.current.length > 0)
      if (stillMoving) {
        rafRef.current = requestAnimationFrame((ts) => drawFrame(ts))
      } else {
        cur.x = target.x
        cur.y = target.y
      }
    }

    const handleMetric = (next: CursorMetric | null) => {
      const prev = targetRef.current
      targetRef.current = next

      const hasCustomCursor = Boolean(next && (next.thickness !== 2 || next.rounded))
      syncNativeCursorSuppression(hasCustomCursor)

      if (!next || !next.visible || next.cursorVisible === false) {
        stopBlinkTimer()
        trailRef.current = []
        if (rafRef.current) {
          cancelAnimationFrame(rafRef.current)
          rafRef.current = 0
        }
        clearCanvas()
        return
      }

      const activeMode = modeOverrideRef.current ?? next.shader ?? cursorShaderGet()
      const trailEnabled = activeMode !== 'off' && !reducedRef.current

      if (!trailEnabled && !hasCustomCursor) {
        stopBlinkTimer()
        trailRef.current = []
        if (rafRef.current) {
          cancelAnimationFrame(rafRef.current)
          rafRef.current = 0
        }
        clearCanvas()
        return
      }

      const sizeChanged =
        !prev ||
        Math.abs(prev.width - next.width) > 0.5 ||
        Math.abs(prev.height - next.height) > 0.5
      const moved =
        !prev ||
        Math.abs(prev.x - next.x) > 0.5 ||
        Math.abs(prev.y - next.y) > 0.5

      if (sizeChanged) {
        // P2-2: Snap cursor immediately on mobile zoom/scale or font metric change (no stale unscaled trail).
        trailRef.current = []
        currentRef.current = { x: next.x, y: next.y, w: next.width, h: next.height }
      } else if (moved) {
        const now = performance.now()
        if (!currentRef.current || !trailEnabled) {
          currentRef.current = { x: next.x, y: next.y, w: next.width, h: next.height }
        } else {
          trailRef.current.push({
            x: currentRef.current.x,
            y: currentRef.current.y,
            w: currentRef.current.w,
            h: currentRef.current.h,
            born: now,
          })
          if (trailRef.current.length > 14) {
            trailRef.current.splice(0, trailRef.current.length - 14)
          }
        }
      }

      syncBlinkTimer(Boolean(next.blink && hasCustomCursor && !reducedRef.current), moved || sizeChanged)

      if (trailEnabled && moved) {
        if (!rafRef.current) {
          rafRef.current = requestAnimationFrame((ts) => drawFrame(ts))
        }
      } else if (!rafRef.current) {
        // Static repaint (0 ongoing rAF loops!)
        rafRef.current = requestAnimationFrame((ts) => drawFrame(ts, true))
      }
    }

    pushMetricRef.current = handleMetric
    const unsubChannel = channel ? channel.subscribe(handleMetric) : undefined

    // Immediately clear canvas & reset trail/interpolated cursor on container resize so
    // no stale ghost hollow cursor box ever lingers after dock switches or drawer resizes.
    let ro: ResizeObserver | null = null
    const parentEl = canvasRef.current?.parentElement
    if (parentEl && typeof ResizeObserver !== 'undefined') {
      ro = new ResizeObserver(() => {
        if (rafRef.current) {
          cancelAnimationFrame(rafRef.current)
          rafRef.current = 0
        }
        trailRef.current = []
        currentRef.current = null
        const c = canvasRef.current
        if (c) {
          const dpr = Math.min(window.devicePixelRatio || 1, 3)
          const wantW = Math.max(1, Math.floor(parentEl.clientWidth * dpr))
          const wantH = Math.max(1, Math.floor(parentEl.clientHeight * dpr))
          if (c.width !== wantW || c.height !== wantH) {
            c.width = wantW
            c.height = wantH
          } else {
            clearCanvas()
          }
        }
        const latest = channel?.getLatest() ?? targetRef.current
        if (latest && latest.visible && latest.cursorVisible !== false) {
          targetRef.current = latest
          rafRef.current = requestAnimationFrame((ts) => drawFrame(ts, true))
        } else {
          targetRef.current = null
        }
      })
      ro.observe(parentEl)
    }

    // Live prefers-reduced-motion media query listener
    let mq: MediaQueryList | null = null
    const onMqChange = () => {
      if (!mq) return
      reducedRef.current = mq.matches
      if (mq.matches) {
        stopBlinkTimer()
        trailRef.current = []
        if (rafRef.current) {
          cancelAnimationFrame(rafRef.current)
          rafRef.current = 0
        }
      } else {
        const curTarget = targetRef.current
        const hasCustom = Boolean(curTarget && (curTarget.thickness !== 2 || curTarget.rounded))
        syncBlinkTimer(Boolean(curTarget && curTarget.visible && curTarget.cursorVisible !== false && curTarget.blink && hasCustom), true)
      }
      drawFrame(performance.now(), true)
    }
    if (typeof window !== 'undefined' && typeof window.matchMedia === 'function') {
      mq = window.matchMedia('(prefers-reduced-motion: reduce)')
      mq.addEventListener('change', onMqChange)
    }

    return () => {
      stopBlinkTimer()
      syncNativeCursorSuppression(false)
      unsubChannel?.()
      ro?.disconnect()
      mq?.removeEventListener('change', onMqChange)
      if (rafRef.current) {
        cancelAnimationFrame(rafRef.current)
        rafRef.current = 0
      }
    }
  }, [channel])

  // Backward-compatible prop support when `cursor` prop is passed directly
  useEffect(() => {
    if (channel) return
    pushMetricRef.current(cursor ?? null)
  }, [channel, cursor, mode])

  return (
    <canvas
      ref={canvasRef}
      aria-hidden
      className="pointer-events-none absolute inset-0 z-[2] size-full"
    />
  )
}

function drawRoundedRect(
  ctx: CanvasRenderingContext2D,
  x: number,
  y: number,
  w: number,
  h: number,
  r: number,
) {
  if (r <= 0) {
    ctx.beginPath()
    ctx.rect(x, y, w, h)
    return
  }
  const rr = Math.min(r, w / 2, h / 2)
  ctx.beginPath()
  ctx.moveTo(x + rr, y)
  ctx.lineTo(x + w - rr, y)
  ctx.quadraticCurveTo(x + w, y, x + w, y + rr)
  ctx.lineTo(x + w, y + h - rr)
  ctx.quadraticCurveTo(x + w, y + h, x + w - rr, y + h)
  ctx.lineTo(x + rr, y + h)
  ctx.quadraticCurveTo(x, y + h, x, y + h - rr)
  ctx.lineTo(x, y + rr)
  ctx.quadraticCurveTo(x, y, x + rr, y)
  ctx.closePath()
}
