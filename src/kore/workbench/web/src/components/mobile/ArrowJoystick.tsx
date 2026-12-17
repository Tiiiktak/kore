// REX-inspired ergonomic thumb Arrow Joystick (36x36 visual puck inside 44x44 hit target).
// Interaction contract:
// - Plain tap (< 12px displacement) = no-op (prevents accidental cursor/history jumps).
// - Quick directional flick (>= 12px) = emits 1 arrow immediately.
// - Hold + slide (>= 12px deadzone) = continuous repeat with independent vertical (~135ms,
//   slower for TUI menus & shell history) vs horizontal (~75ms) intervals + diagonal hysteresis.
// - `touch-action: none` suppresses iOS edge swipe-back & parent horizontal scroll conflicts.
import {
  useEffect,
  useRef,
  useState,
  type PointerEvent as ReactPointerEvent,
  type TouchEvent as ReactTouchEvent,
} from 'react'
import { cn } from '@/lib/utils'

export type ArrowDirection = 'up' | 'down' | 'left' | 'right'

export interface ArrowJoystickProps {
  onArrow: (dir: ArrowDirection, count?: number) => void
  /** Initial delay (ms) before continuous hold-repeat begins. Default: 240ms */
  repeatDelayMs?: number
  /** Repeat interval (ms) for vertical arrows (up/down). Default: 135ms */
  verticalIntervalMs?: number
  /** Repeat interval (ms) for horizontal arrows (left/right). Default: 75ms */
  horizontalIntervalMs?: number
  /** Deadzone radius in px before a direction engages. Default: 12px */
  deadzonePx?: number
  /** Enable subtle haptic pulse on Android / supporting browsers. Default: true */
  haptics?: boolean
  disabled?: boolean
  className?: string
}

const DEFAULT_DEADZONE_PX = 12
const DEFAULT_REPEAT_DELAY_MS = 240
const DEFAULT_VERTICAL_INTERVAL_MS = 135
const DEFAULT_HORIZONTAL_INTERVAL_MS = 75
const AXIS_SWITCH_RATIO = 1.55
const MAX_VISUAL_TRAVEL_PX = 7

function pulseHaptic(enabled: boolean, ms = 8): void {
  if (!enabled) return
  try {
    if (typeof navigator !== 'undefined' && typeof navigator.vibrate === 'function') {
      navigator.vibrate(ms)
    }
  } catch {
    /* ignore */
  }
}

function isHorizontal(dir: ArrowDirection): boolean {
  return dir === 'left' || dir === 'right'
}

function resolveDirection(
  dx: number,
  dy: number,
  deadzone: number,
  current: ArrowDirection | null,
): ArrowDirection | null {
  const dist = Math.hypot(dx, dy)
  const releaseRadius = Math.max(5, deadzone * 0.58)
  if (current && dist < releaseRadius) return null
  if (!current && dist < deadzone) return null

  const absX = Math.abs(dx)
  const absY = Math.abs(dy)

  if (!current) {
    if (absX >= absY) return dx >= 0 ? 'right' : 'left'
    return dy >= 0 ? 'down' : 'up'
  }

  // Diagonal hysteresis: stay locked on the active axis unless the perpendicular
  // axis clearly dominates (> 1.55x) AND crosses the deadzone threshold.
  if (isHorizontal(current)) {
    if (absY >= deadzone && absY > absX * AXIS_SWITCH_RATIO) {
      return dy >= 0 ? 'down' : 'up'
    }
    if (absX >= releaseRadius) {
      return dx >= 0 ? 'right' : 'left'
    }
    return current
  }

  // Currently locked on vertical axis
  if (absX >= deadzone && absX > absY * AXIS_SWITCH_RATIO) {
    return dx >= 0 ? 'right' : 'left'
  }
  if (absY >= releaseRadius) {
    return dy >= 0 ? 'down' : 'up'
  }
  return current
}

export function ArrowJoystick({
  onArrow,
  repeatDelayMs = DEFAULT_REPEAT_DELAY_MS,
  verticalIntervalMs = DEFAULT_VERTICAL_INTERVAL_MS,
  horizontalIntervalMs = DEFAULT_HORIZONTAL_INTERVAL_MS,
  deadzonePx = DEFAULT_DEADZONE_PX,
  haptics = true,
  disabled = false,
  className,
}: ArrowJoystickProps) {
  const [visual, setVisual] = useState<{
    active: boolean
    dir: ArrowDirection | null
    tx: number
    ty: number
    pulseSeq: number
  }>({
    active: false,
    dir: null,
    tx: 0,
    ty: 0,
    pulseSeq: 0,
  })

  const onArrowRef = useRef(onArrow)
  const configRef = useRef({
    repeatDelayMs,
    verticalIntervalMs,
    horizontalIntervalMs,
    deadzonePx,
    haptics,
  })
  useEffect(() => {
    onArrowRef.current = onArrow
    configRef.current = {
      repeatDelayMs,
      verticalIntervalMs,
      horizontalIntervalMs,
      deadzonePx,
      haptics,
    }
  }, [onArrow, repeatDelayMs, verticalIntervalMs, horizontalIntervalMs, deadzonePx, haptics])

  const pointerIdRef = useRef<number | null>(null)
  const originRef = useRef({ x: 0, y: 0 })
  const lockedDirRef = useRef<ArrowDirection | null>(null)
  const emittedThisGestureRef = useRef(false)
  const timerRef = useRef<ReturnType<typeof setTimeout> | 0>(0)

  const clearRepeatTimer = () => {
    if (timerRef.current) {
      clearTimeout(timerRef.current)
      timerRef.current = 0
    }
  }

  const resetAll = () => {
    pointerIdRef.current = null
    lockedDirRef.current = null
    emittedThisGestureRef.current = false
    clearRepeatTimer()
    setVisual((prev) =>
      prev.active || prev.dir !== null || prev.tx !== 0 || prev.ty !== 0
        ? { active: false, dir: null, tx: 0, ty: 0, pulseSeq: prev.pulseSeq }
        : prev,
    )
  }

  useEffect(() => {
    const onBlur = () => resetAll()
    const onVis = () => {
      if (document.hidden) resetAll()
    }
    window.addEventListener('blur', onBlur)
    document.addEventListener('visibilitychange', onVis)
    return () => {
      window.removeEventListener('blur', onBlur)
      document.removeEventListener('visibilitychange', onVis)
      clearRepeatTimer()
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

  const emitAndSchedule = (dir: ArrowDirection, isFirstForDir: boolean) => {
    const cfg = configRef.current
    emittedThisGestureRef.current = true
    onArrowRef.current(dir, 1)
    pulseHaptic(cfg.haptics, isFirstForDir ? 8 : 5)
    setVisual((prev) => ({ ...prev, dir, pulseSeq: prev.pulseSeq + 1 }))

    clearRepeatTimer()
    const nextDelay = isFirstForDir
      ? cfg.repeatDelayMs
      : isHorizontal(dir)
        ? cfg.horizontalIntervalMs
        : cfg.verticalIntervalMs

    timerRef.current = setTimeout(() => {
      if (pointerIdRef.current === null || lockedDirRef.current !== dir) return
      emitAndSchedule(dir, false)
    }, nextDelay)
  }

  const handlePointerDown = (e: ReactPointerEvent<HTMLDivElement>) => {
    if (disabled) return
    if (e.pointerType === 'mouse' && e.button !== 0) return
    e.preventDefault()
    e.stopPropagation()
    pointerIdRef.current = e.pointerId
    originRef.current = { x: e.clientX, y: e.clientY }
    lockedDirRef.current = null
    emittedThisGestureRef.current = false
    clearRepeatTimer()
    try {
      e.currentTarget.setPointerCapture(e.pointerId)
    } catch {
      /* ignore */
    }
    setVisual((prev) => ({ ...prev, active: true, dir: null, tx: 0, ty: 0 }))
  }

  const handlePointerMove = (e: ReactPointerEvent<HTMLDivElement>) => {
    if (pointerIdRef.current !== e.pointerId) return
    e.preventDefault()
    e.stopPropagation()

    const dx = e.clientX - originRef.current.x
    const dy = e.clientY - originRef.current.y
    const dist = Math.hypot(dx, dy)
    const clampedDist = Math.min(dist, MAX_VISUAL_TRAVEL_PX)
    const tx = dist > 0.5 ? (dx / dist) * clampedDist : 0
    const ty = dist > 0.5 ? (dy / dist) * clampedDist : 0

    const nextDir = resolveDirection(dx, dy, configRef.current.deadzonePx, lockedDirRef.current)
    if (nextDir !== lockedDirRef.current) {
      lockedDirRef.current = nextDir
      clearRepeatTimer()
      if (nextDir) {
        emitAndSchedule(nextDir, true)
      }
    }

    setVisual((prev) => ({ ...prev, active: true, dir: nextDir, tx, ty }))
  }

  const handlePointerUp = (e: ReactPointerEvent<HTMLDivElement>) => {
    if (pointerIdRef.current !== e.pointerId) return
    e.preventDefault()
    e.stopPropagation()

    // Support ultra-quick directional flicks where pointerup carries the flick delta
    // before an intermediate pointermove crossed the deadzone.
    if (!emittedThisGestureRef.current) {
      const dx = e.clientX - originRef.current.x
      const dy = e.clientY - originRef.current.y
      const flickDir = resolveDirection(dx, dy, configRef.current.deadzonePx, null)
      if (flickDir) {
        onArrowRef.current(flickDir, 1)
        pulseHaptic(configRef.current.haptics, 8)
      }
    }
    resetAll()
  }

  const stopTouchPropagation = (e: ReactTouchEvent<HTMLDivElement>) => {
    e.stopPropagation()
  }

  const activeDir = visual.dir

  return (
    <div
      role="application"
      aria-label="方向摇杆（轻拂发送单次方向键，按住滑动连发，轻点无操作）"
      title="轻拂单步 · 按住滑动连发"
      data-arrow-joystick=""
      data-active-dir={activeDir || undefined}
      style={{ touchAction: 'none' }}
      onPointerDown={handlePointerDown}
      onPointerMove={handlePointerMove}
      onPointerUp={handlePointerUp}
      onPointerCancel={handlePointerUp}
      onLostPointerCapture={resetAll}
      onTouchStart={stopTouchPropagation}
      onTouchMove={stopTouchPropagation}
      onTouchEnd={stopTouchPropagation}
      onTouchCancel={stopTouchPropagation}
      className={cn(
        'relative flex size-[44px] shrink-0 touch-none items-center justify-center select-none',
        disabled && 'pointer-events-none opacity-45',
        className,
      )}
    >
      {/* 36x36 visual thumb puck inside the 44x44 accessible hit target */}
      <div
        className={cn(
          'relative flex size-[36px] items-center justify-center rounded-full border transition-colors duration-100',
          visual.active
            ? 'border-[var(--claude)]/75 bg-[var(--claude)]/14 shadow-[0_0_12px_-2px_color-mix(in_srgb,var(--claude)_55%,transparent)]'
            : 'border-border/80 bg-secondary/95 dark:border-white/[0.12] dark:bg-[#22232a]',
        )}
      >
        {/* Subtle directional glow indicators */}
        <span
          aria-hidden="true"
          className={cn(
            'pointer-events-none absolute top-[3px] left-1/2 h-[3px] w-[7px] -translate-x-1/2 rounded-full transition-all duration-75',
            activeDir === 'up'
              ? 'scale-125 bg-[var(--claude)] shadow-[0_0_6px_var(--claude)]'
              : 'bg-muted-foreground/45',
          )}
        />
        <span
          aria-hidden="true"
          className={cn(
            'pointer-events-none absolute bottom-[3px] left-1/2 h-[3px] w-[7px] -translate-x-1/2 rounded-full transition-all duration-75',
            activeDir === 'down'
              ? 'scale-125 bg-[var(--claude)] shadow-[0_0_6px_var(--claude)]'
              : 'bg-muted-foreground/45',
          )}
        />
        <span
          aria-hidden="true"
          className={cn(
            'pointer-events-none absolute top-1/2 left-[3px] h-[7px] w-[3px] -translate-y-1/2 rounded-full transition-all duration-75',
            activeDir === 'left'
              ? 'scale-125 bg-[var(--claude)] shadow-[0_0_6px_var(--claude)]'
              : 'bg-muted-foreground/45',
          )}
        />
        <span
          aria-hidden="true"
          className={cn(
            'pointer-events-none absolute top-1/2 right-[3px] h-[7px] w-[3px] -translate-y-1/2 rounded-full transition-all duration-75',
            activeDir === 'right'
              ? 'scale-125 bg-[var(--claude)] shadow-[0_0_6px_var(--claude)]'
              : 'bg-muted-foreground/45',
          )}
        />

        {/* Movable inner thumb nub */}
        <span
          aria-hidden="true"
          className={cn(
            'pointer-events-none size-[14px] rounded-full transition-colors duration-75',
            activeDir
              ? 'bg-[var(--claude)] shadow-[0_0_8px_color-mix(in_srgb,var(--claude)_75%,transparent)]'
              : visual.active
                ? 'bg-foreground/75'
                : 'bg-foreground/45 dark:bg-foreground/55',
          )}
          style={{
            transform: `translate3d(${visual.tx.toFixed(1)}px, ${visual.ty.toFixed(1)}px, 0)`,
          }}
        />
      </div>
    </div>
  )
}
