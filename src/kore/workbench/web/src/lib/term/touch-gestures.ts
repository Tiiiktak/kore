// 120Hz Touch Craft Controller for Kore Mobile Terminals:
// - Axis-locked touch gesture state machine (`scroll-y` vs `pan-x` in `pan` mode)
// - REX Coast-Tap Rule: tapping while inertial momentum is coasting ONLY stops momentum —
//   NEVER triggers keyboard focus, link click, or cursor move!
// - Frame-rate-independent (60Hz / 120Hz ProMotion) inertial scrollback in normal buffer
// - Alt-Screen Scroll Synthesis: SGR mouse wheel (`\x1b[<64;c;rM` / `\x1b[<65;c;rM`) when
//   mouse reporting is active, or DECCKM-aware Up/Down arrows otherwise
// - 2-finger Pinch-to-Zoom font scaling (8px..20px) with live HUD callback
// - Selection Mode cleanly suspends custom touch scroll / mouse capture for native text selection
import type { Terminal } from '@xterm/xterm'
import { clampMobileFontSize, type MobileDisplayMode } from './mobile-display'

export interface TouchGestureOptions {
  host: HTMLElement
  getTerm: () => Terminal
  getDisplayMode: () => MobileDisplayMode
  isSelectionMode: () => boolean
  isMouseTrackingActive: () => boolean
  isDecckmActive: () => boolean
  getFontSize: () => number
  onPinchFontChange: (nextFontPx: number, committed: boolean) => void
  onTapTerminal: (clientX: number, clientY: number) => void
  sendRaw: (seq: string) => void
}

type GesturePhase = 'idle' | 'pending' | 'scroll-y' | 'pan-x' | 'pinch'

const AXIS_LOCK_PX = 8
const TAP_MAX_DURATION_MS = 260
const MIN_INERTIA_VELOCITY = 0.22 // px / ms
const DECEL_PER_16MS = 0.935
const VELOCITY_STOP_THRESHOLD = 0.04

function touchDistance(a: Touch, b: Touch): number {
  const dx = a.clientX - b.clientX
  const dy = a.clientY - b.clientY
  return Math.hypot(dx, dy)
}

export class TouchGestureController {
  private readonly opts: TouchGestureOptions
  private phase: GesturePhase = 'idle'
  private startX = 0
  private startY = 0
  private startTs = 0
  private lastX = 0
  private lastY = 0
  private lastTs = 0
  private accumY = 0
  private vx = 0
  private vy = 0
  private coastStopped = false

  // 2-finger pinch state
  private pinchStartDist = 0
  private pinchStartFont = 13
  private lastPinchFont = 13

  // 120Hz rAF inertial momentum state
  private momentumRaf = 0
  private momentumAxis: 'x' | 'y' | null = null
  private momentumVel = 0
  private momentumLastTs = 0
  private momentumAccumY = 0
  private lastTouchClientX = 0
  private lastTouchClientY = 0
  private cachedCellH = 0

  private disposed = false

  constructor(opts: TouchGestureOptions) {
    this.opts = opts
    const { host } = opts
    host.addEventListener('touchstart', this.onTouchStart, { passive: true })
    host.addEventListener('touchmove', this.onTouchMove, { passive: false })
    host.addEventListener('touchend', this.onTouchEnd, { passive: false })
    host.addEventListener('touchcancel', this.onTouchCancel, { passive: true })
  }

  private isCoasting(): boolean {
    return this.momentumRaf !== 0
  }

  public stopMomentum(): boolean {
    if (!this.momentumRaf) return false
    cancelAnimationFrame(this.momentumRaf)
    this.momentumRaf = 0
    this.momentumAxis = null
    this.momentumVel = 0
    this.momentumAccumY = 0
    return true
  }

  private measureCellHeightPx(): number {
    const term = this.opts.getTerm()
    const screen = this.opts.host.querySelector('.xterm-screen') as HTMLElement | null
    if (screen && term.rows > 0) {
      const h = screen.getBoundingClientRect().height / term.rows
      if (Number.isFinite(h) && h > 4) return h
    }
    return (term.rows ? this.opts.host.clientHeight / term.rows : 0) || 18
  }

  private cellHeightPx(): number {
    if (this.cachedCellH > 4) return this.cachedCellH
    const h = this.measureCellHeightPx()
    this.cachedCellH = h
    return h
  }

  private pointerToCell(clientX: number, clientY: number): { col: number; row: number } {
    const term = this.opts.getTerm()
    const screen = this.opts.host.querySelector('.xterm-screen') as HTMLElement | null
    if (!screen || term.cols <= 0 || term.rows <= 0) return { col: 1, row: 1 }
    const rect = screen.getBoundingClientRect()
    if (rect.width <= 0 || rect.height <= 0) return { col: 1, row: 1 }
    const col = Math.max(1, Math.min(term.cols, Math.floor(((clientX - rect.left) / rect.width) * term.cols) + 1))
    const row = Math.max(1, Math.min(term.rows, Math.floor(((clientY - rect.top) / rect.height) * term.rows) + 1))
    return { col, row }
  }

  // P0-2: Pan `host.scrollTop` seamlessly when `.xterm-screen` overflows `host.clientHeight`
  // (e.g. `pan` mode with 50-row desktop session or `fit`+keyboard frozen-rows mode).
  // Returns the unconsumed vertical delta (preserving sign).
  private panHostVertical(deltaY: number): number {
    const { host } = this.opts
    const maxTop = Math.max(0, host.scrollHeight - host.clientHeight)
    if (maxTop <= 1 || deltaY === 0) return deltaY
    const before = host.scrollTop
    const target = Math.max(0, Math.min(maxTop, before - deltaY))
    const applied = before - target
    if (Math.abs(applied) > 0.01) {
      host.scrollTop = target
    }
    return deltaY - applied
  }

  private applyVerticalDelta(deltaY: number, clientX: number, clientY: number, isMomentum = false): boolean {
    const term = this.opts.getTerm()
    const cellH = this.cellHeightPx()
    const { host } = this.opts
    const maxTop = Math.max(0, host.scrollHeight - host.clientHeight)

    if (term.buffer.active.type === 'normal') {
      let remDeltaY = deltaY
      let hostMoved = false

      // Dragging DOWN (deltaY > 0 -> scrolling UP toward top/history):
      // pan `host.scrollTop` up to 0 FIRST, then flow seamlessly into xterm scrollback.
      if (remDeltaY > 0 && host.scrollTop > 0.5) {
        const afterPan = this.panHostVertical(remDeltaY)
        hostMoved = Math.abs(afterPan - remDeltaY) > 0.25
        remDeltaY = afterPan
        if (remDeltaY <= 0.25) {
          return hostMoved || !isMomentum
        }
      }

      // Dragging UP (deltaY < 0 -> scrolling DOWN toward bottom prompt/cursor):
      // if already at bottom of xterm scrollback, pan `host.scrollTop` directly down to bottom rows.
      if (remDeltaY < 0 && term.buffer.active.viewportY >= term.buffer.active.baseY) {
        const afterPan = this.panHostVertical(remDeltaY)
        const moved = Math.abs(afterPan - remDeltaY) > 0.25
        if (isMomentum && !moved) return false
        return true
      }

      const accum = (isMomentum ? this.momentumAccumY : this.accumY) + remDeltaY
      const lines = Math.trunc(accum / cellH)
      const rem = accum - lines * cellH
      if (isMomentum) this.momentumAccumY = rem
      else this.accumY = rem
      if (lines !== 0) {
        const before = term.buffer.active.viewportY
        const baseY = term.buffer.active.baseY
        term.scrollLines(-lines)
        const after = term.buffer.active.viewportY
        const scrolledLines = after - before // positive when scrolling down

        // If dragging UP (lines < 0 -> scrolling down) hit baseY with remaining lines, spill seamlessly into host.scrollTop!
        if (lines < 0 && maxTop > 1 && after >= baseY) {
          const unusedLines = Math.max(0, -lines - scrolledLines)
          if (unusedLines > 0) {
            const spillPx = -(unusedLines * cellH)
            const afterSpill = this.panHostVertical(spillPx)
            if (Math.abs(afterSpill - spillPx) > 0.25) {
              hostMoved = true
            }
          }
        }

        // Stop coasting cleanly if we hit scrollback AND host scrollTop boundary
        if (isMomentum && after === before && !hostMoved) {
          return false
        }
      }
      return true
    }

    // Alternate screen (vim, htop, tmux, less, Claude/Codex fullscreen TUI):
    // When host has vertical overflow (e.g. desktop 50-row TUI in mobile `pan` mode),
    // pan `host.scrollTop` first so bottom prompt/status bar is ALWAYS reachable before synthesizing scroll events.
    let remDeltaY = deltaY
    if (maxTop > 1) {
      const canPanHost =
        (remDeltaY > 0 && host.scrollTop > 0.5) ||
        (remDeltaY < 0 && host.scrollTop < maxTop - 0.5)
      if (canPanHost) {
        const afterPan = this.panHostVertical(remDeltaY)
        const moved = Math.abs(afterPan - remDeltaY) > 0.25
        remDeltaY = afterPan
        if (Math.abs(remDeltaY) <= 0.25) {
          return moved || !isMomentum
        }
      }
    }

    const stepPx = this.opts.isMouseTrackingActive() ? cellH * 1.15 : cellH * 1.45
    const accum = (isMomentum ? this.momentumAccumY : this.accumY) + remDeltaY
    const rawTicks = Math.trunc(accum / stepPx)
    const rem = accum - rawTicks * stepPx
    if (isMomentum) this.momentumAccumY = rem
    else this.accumY = rem
    if (rawTicks === 0) return true

    // Positive deltaY (finger drags down) = scroll UP into older content
    const scrollUp = rawTicks > 0
    const ticks = Math.min(isMomentum ? 2 : 3, Math.abs(rawTicks))

    if (this.opts.isMouseTrackingActive()) {
      const { col, row } = this.pointerToCell(clientX, clientY)
      const btn = scrollUp ? 64 : 65
      const seq = `\x1b[<${btn};${col};${row}M`
      this.opts.sendRaw(seq.repeat(ticks))
    } else {
      const seq = this.opts.isDecckmActive()
        ? scrollUp
          ? '\x1bOA'
          : '\x1bOB'
        : scrollUp
          ? '\x1b[A'
          : '\x1b[B'
      this.opts.sendRaw(seq.repeat(ticks))
    }
    return true
  }

  private applyHorizontalDelta(deltaX: number): boolean {
    const { host } = this.opts
    const maxScroll = Math.max(0, host.scrollWidth - host.clientWidth)
    if (maxScroll <= 0) return false
    const before = host.scrollLeft
    const next = Math.max(0, Math.min(maxScroll, before - deltaX))
    host.scrollLeft = next
    return Math.abs(next - before) > 0.25
  }

  private startMomentum(axis: 'x' | 'y', initialVelPxPerMs: number): void {
    this.stopMomentum()
    if (this.disposed || Math.abs(initialVelPxPerMs) < MIN_INERTIA_VELOCITY) return
    this.momentumAxis = axis
    this.momentumVel = initialVelPxPerMs
    this.momentumLastTs = performance.now()
    this.momentumAccumY = 0

    const step = (now: number) => {
      if (this.disposed || !this.momentumAxis) {
        this.momentumRaf = 0
        return
      }
      const dt = Math.max(1, Math.min(48, now - this.momentumLastTs))
      this.momentumLastTs = now

      const delta = this.momentumVel * dt
      let keepGoing = true
      if (this.momentumAxis === 'y') {
        keepGoing = this.applyVerticalDelta(delta, this.lastTouchClientX, this.lastTouchClientY, true)
      } else {
        keepGoing = this.applyHorizontalDelta(delta)
      }

      // Frame-rate-independent exponential decay (identical feel on 60Hz & 120Hz ProMotion)
      this.momentumVel *= Math.pow(DECEL_PER_16MS, dt / 16.667)

      if (!keepGoing || Math.abs(this.momentumVel) < VELOCITY_STOP_THRESHOLD) {
        this.momentumRaf = 0
        this.momentumAxis = null
        this.momentumVel = 0
        return
      }
      this.momentumRaf = requestAnimationFrame(step)
    }

    this.momentumRaf = requestAnimationFrame(step)
  }

  private readonly onTouchStart = (e: TouchEvent): void => {
    if (this.disposed || this.opts.isSelectionMode()) return

    // REX Coast-Tap Rule: touching while coasting ONLY stops momentum!
    const wasCoasting = this.isCoasting()
    if (wasCoasting) {
      this.stopMomentum()
      this.coastStopped = true
    } else {
      this.coastStopped = false
    }

    if (e.touches.length === 2) {
      this.phase = 'pinch'
      this.pinchStartDist = Math.max(10, touchDistance(e.touches[0], e.touches[1]))
      this.pinchStartFont = this.opts.getFontSize()
      this.lastPinchFont = this.pinchStartFont
      return
    }

    if (e.touches.length !== 1) {
      this.phase = 'idle'
      return
    }

    // Measure once per touch gesture instead of forcing layout reflow on every touchmove/rAF frame.
    this.cachedCellH = this.measureCellHeightPx()

    const t = e.touches[0]
    const now = performance.now()
    this.phase = 'pending'
    this.startX = t.clientX
    this.startY = t.clientY
    this.lastX = t.clientX
    this.lastY = t.clientY
    this.lastTouchClientX = t.clientX
    this.lastTouchClientY = t.clientY
    this.startTs = now
    this.lastTs = now
    this.accumY = 0
    this.vx = 0
    this.vy = 0
  }

  private readonly onTouchMove = (e: TouchEvent): void => {
    if (this.disposed || this.opts.isSelectionMode()) return

    // 2-finger Pinch-to-Zoom font scaling (8px..20px)
    if (e.touches.length === 2) {
      if (this.phase !== 'pinch') {
        this.phase = 'pinch'
        this.pinchStartDist = Math.max(10, touchDistance(e.touches[0], e.touches[1]))
        this.pinchStartFont = this.opts.getFontSize()
        this.lastPinchFont = this.pinchStartFont
      }
      const dist = touchDistance(e.touches[0], e.touches[1])
      if (dist > 0 && this.pinchStartDist > 0) {
        const ratio = dist / this.pinchStartDist
        const nextFont = clampMobileFontSize(Math.round(this.pinchStartFont * ratio))
        if (nextFont !== this.lastPinchFont) {
          this.lastPinchFont = nextFont
          this.opts.onPinchFontChange(nextFont, false)
        }
      }
      if (e.cancelable) e.preventDefault()
      return
    }

    if (e.touches.length !== 1 || this.phase === 'idle' || this.phase === 'pinch') return

    const t = e.touches[0]
    const now = performance.now()
    const dt = Math.max(1, now - this.lastTs)
    const dx = t.clientX - this.lastX
    const dy = t.clientY - this.lastY
    this.lastX = t.clientX
    this.lastY = t.clientY
    this.lastTouchClientX = t.clientX
    this.lastTouchClientY = t.clientY
    this.lastTs = now

    if (this.phase === 'pending') {
      const totalDx = t.clientX - this.startX
      const totalDy = t.clientY - this.startY
      if (Math.hypot(totalDx, totalDy) < AXIS_LOCK_PX) return

      const mode = this.opts.getDisplayMode()
      const canPanX =
        (mode === 'pan' || mode === 'zoom') &&
        this.opts.host.scrollWidth > this.opts.host.clientWidth + 2
      if (canPanX && Math.abs(totalDx) > Math.abs(totalDy) * 1.2) {
        this.phase = 'pan-x'
      } else {
        this.phase = 'scroll-y'
      }
    }

    // Exponentially-smoothed velocity for natural inertial release
    const instVx = dx / dt
    const instVy = dy / dt
    this.vx = this.vx * 0.6 + instVx * 0.4
    this.vy = this.vy * 0.6 + instVy * 0.4

    if (this.phase === 'pan-x') {
      this.applyHorizontalDelta(dx)
      if (e.cancelable) e.preventDefault()
    } else if (this.phase === 'scroll-y') {
      this.applyVerticalDelta(dy, t.clientX, t.clientY, false)
      if (e.cancelable) e.preventDefault()
    }
  }

  private readonly onTouchEnd = (e: TouchEvent): void => {
    if (this.disposed || this.opts.isSelectionMode()) return

    if (this.phase === 'pinch') {
      if (e.touches.length === 0) {
        this.phase = 'idle'
        this.opts.onPinchFontChange(this.lastPinchFont, true)
      }
      return
    }

    if (this.phase === 'pending') {
      const elapsed = performance.now() - this.startTs
      const wasCoastStop = this.coastStopped
      this.phase = 'idle'
      this.coastStopped = false

      if (wasCoastStop) {
        // REX Coast-Tap Rule: swallow tap so momentum stop NEVER pops keyboard, moves cursor, or clicks links!
        if (e.cancelable) e.preventDefault()
        e.stopPropagation()
        return
      }

      if (elapsed <= TAP_MAX_DURATION_MS) {
        this.opts.onTapTerminal(this.startX, this.startY)
      }
      return
    }

    const finishedPhase = this.phase
    this.phase = 'idle'
    this.coastStopped = false

    const staleMs = performance.now() - this.lastTs
    if (staleMs < 90) {
      if (finishedPhase === 'scroll-y') {
        this.startMomentum('y', this.vy)
      } else if (finishedPhase === 'pan-x') {
        this.startMomentum('x', this.vx)
      }
    }
  }

  private readonly onTouchCancel = (): void => {
    if (this.phase === 'pinch') {
      this.opts.onPinchFontChange(this.lastPinchFont, true)
    }
    this.phase = 'idle'
    this.coastStopped = false
  }

  public dispose(): void {
    if (this.disposed) return
    this.disposed = true
    this.stopMomentum()
    const { host } = this.opts
    host.removeEventListener('touchstart', this.onTouchStart)
    host.removeEventListener('touchmove', this.onTouchMove)
    host.removeEventListener('touchend', this.onTouchEnd)
    host.removeEventListener('touchcancel', this.onTouchCancel)
  }
}
