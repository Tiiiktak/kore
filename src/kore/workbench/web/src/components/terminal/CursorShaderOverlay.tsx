// REX-40: Smooth interpolated cursor + Canvas2D cursor trail shader overlay
// Modes: off | warp | sweep | comet | blaze | gradient
// Capped at 30 FPS for ambient trail fade and automatically disabled under prefers-reduced-motion.
import { useEffect, useRef } from 'react'
import type { CursorMetric } from '@/lib/term/terminal'
import { cursorShaderGet, prefersReducedMotion, type CursorShaderMode } from '@/lib/term/settings'

export interface CursorShaderOverlayProps {
  cursor: CursorMetric | null
  mode?: CursorShaderMode
}

interface TrailPoint {
  x: number
  y: number
  w: number
  h: number
  born: number
}

const FRAME_BUDGET_MS = 1000 / 30 // 30 FPS cap for battery efficiency (REX-33 / REX-40)
const TRAIL_TTL_MS = 220

export function CursorShaderOverlay({ cursor, mode }: CursorShaderOverlayProps) {
  const canvasRef = useRef<HTMLCanvasElement>(null)
  const targetRef = useRef<CursorMetric | null>(null)
  const currentRef = useRef<{ x: number; y: number; w: number; h: number } | null>(null)
  const trailRef = useRef<TrailPoint[]>([])
  const rafRef = useRef<number>(0)
  const lastDrawRef = useRef<number>(0)

  const activeMode = mode ?? cursorShaderGet()
  const reduced = prefersReducedMotion()
  const enabled = activeMode !== 'off' && !reduced

  useEffect(() => {
    if (!enabled) {
      trailRef.current = []
      const c = canvasRef.current
      if (c) {
        const ctx = c.getContext('2d')
        ctx?.clearRect(0, 0, c.width, c.height)
      }
      return
    }
    if (!cursor || !cursor.visible) {
      targetRef.current = cursor
      return
    }

    const prev = targetRef.current
    targetRef.current = cursor
    const moved =
      !prev ||
      Math.abs(prev.x - cursor.x) > 0.5 ||
      Math.abs(prev.y - cursor.y) > 0.5

    if (moved) {
      const now = performance.now()
      if (!currentRef.current) {
        currentRef.current = { x: cursor.x, y: cursor.y, w: cursor.width, h: cursor.height }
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
      startLoop()
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [cursor, enabled, activeMode])

  useEffect(() => {
    return () => {
      if (rafRef.current) cancelAnimationFrame(rafRef.current)
      rafRef.current = 0
    }
  }, [])

  function drawFrame(now: number) {
    rafRef.current = 0
    const canvas = canvasRef.current
    const target = targetRef.current
    if (!canvas || !target || !enabled) return

    // Cap ambient animation frame rate to 30 FPS
    if (now - lastDrawRef.current < FRAME_BUDGET_MS) {
      rafRef.current = requestAnimationFrame(drawFrame)
      return
    }
    lastDrawRef.current = now

    const parent = canvas.parentElement
    if (!parent) return
    const dpr = Math.min(window.devicePixelRatio || 1, 2)
    const cw = Math.max(1, Math.floor(parent.clientWidth))
    const ch = Math.max(1, Math.floor(parent.clientHeight))
    if (canvas.width !== Math.floor(cw * dpr) || canvas.height !== Math.floor(ch * dpr)) {
      canvas.width = Math.floor(cw * dpr)
      canvas.height = Math.floor(ch * dpr)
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
    // Smooth exponential interpolation toward target cell
    const dx = target.x - cur.x
    const dy = target.y - cur.y
    cur.x += dx * 0.42
    cur.y += dy * 0.42
    cur.w = target.width
    cur.h = target.height
    currentRef.current = cur

    // Prune expired trail points
    const alive: TrailPoint[] = []
    for (const pt of trailRef.current) {
      if (now - pt.born < TRAIL_TTL_MS) alive.push(pt)
    }
    trailRef.current = alive

    const color = target.color || '#ffcb6b'
    const radius = target.rounded ? Math.min(3, Math.max(1.5, target.thickness)) : 0

    if (alive.length > 0 && target.visible) {
      if (activeMode === 'warp' || activeMode === 'sweep') {
        const tail = alive[0]
        const age = Math.min(1, (now - tail.born) / TRAIL_TTL_MS)
        const alpha = (1 - age) * (activeMode === 'warp' ? 0.34 : 0.28)
        const grad = ctx.createLinearGradient(tail.x, tail.y, cur.x, cur.y)
        grad.addColorStop(0, 'rgba(255,255,255,0)')
        grad.addColorStop(1, color)
        ctx.globalAlpha = alpha
        ctx.fillStyle = grad
        ctx.beginPath()
        ctx.moveTo(tail.x, tail.y)
        ctx.lineTo(cur.x + cur.w, cur.y)
        ctx.lineTo(cur.x + cur.w, cur.y + cur.h)
        ctx.lineTo(tail.x, tail.y + tail.h)
        ctx.closePath()
        ctx.fill()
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

      // Accent head highlight matching cursor thickness
      ctx.globalAlpha = 0.45
      ctx.strokeStyle = color
      ctx.lineWidth = Math.max(0.5, Math.min(3, target.thickness))
      drawRoundedRect(ctx, cur.x, cur.y, cur.w, cur.h, radius)
      ctx.stroke()
    }

    ctx.restore()

    const stillMoving = Math.abs(dx) > 0.35 || Math.abs(dy) > 0.35 || trailRef.current.length > 0
    if (stillMoving) {
      rafRef.current = requestAnimationFrame(drawFrame)
    } else {
      cur.x = target.x
      cur.y = target.y
    }
  }

  function startLoop() {
    if (!rafRef.current && enabled) {
      rafRef.current = requestAnimationFrame(drawFrame)
    }
  }

  if (!enabled) return null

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
