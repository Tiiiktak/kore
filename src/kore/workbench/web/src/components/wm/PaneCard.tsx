import type React from 'react'
import type { DropZone } from '@/lib/wm/tree'
import { cn } from '@/lib/utils'

export const KORE_PANE_DRAG_MIME = 'application/x-kore-pane'
export const KORE_SESSION_DRAG_MIME = 'application/x-kore-session'

export type PaneDropZone = DropZone

// Compute a 5-zone hit target on a pane:
// - inner 50% × 50% box (25%..75% on both axes) → 'center'
// - outer 25% bands → closest edge ('left' | 'right' | 'top' | 'bottom')
export function computeDropZone(rect: DOMRect, clientX: number, clientY: number): PaneDropZone {
  const w = Math.max(1, rect.width)
  const h = Math.max(1, rect.height)
  const nx = Math.max(0, Math.min(1, (clientX - rect.left) / w))
  const ny = Math.max(0, Math.min(1, (clientY - rect.top) / h))

  if (nx >= 0.25 && nx <= 0.75 && ny >= 0.25 && ny <= 0.75) {
    return 'center'
  }
  const dLeft = nx
  const dRight = 1 - nx
  const dTop = ny
  const dBottom = 1 - ny
  const min = Math.min(dLeft, dRight, dTop, dBottom)
  if (min === dLeft) return 'left'
  if (min === dRight) return 'right'
  if (min === dTop) return 'top'
  return 'bottom'
}

function dropOverlayStyle(zone: PaneDropZone): React.CSSProperties {
  switch (zone) {
    case 'left':
      return { top: 4, left: 4, width: 'calc(50% - 6px)', height: 'calc(100% - 8px)' }
    case 'right':
      return { top: 4, left: 'calc(50% + 2px)', width: 'calc(50% - 6px)', height: 'calc(100% - 8px)' }
    case 'top':
      return { top: 4, left: 4, width: 'calc(100% - 8px)', height: 'calc(50% - 6px)' }
    case 'bottom':
      return { top: 'calc(50% + 2px)', left: 4, width: 'calc(100% - 8px)', height: 'calc(50% - 6px)' }
    case 'center':
      return { top: 4, left: 4, width: 'calc(100% - 8px)', height: 'calc(100% - 8px)' }
  }
}

export function TabDropOverlay({
  zone,
  mode = 'move',
}: {
  zone: PaneDropZone
  mode?: 'move' | 'open'
}) {
  const label =
    zone === 'center' ? (mode === 'move' ? '交换位置' : '在此打开') : '新建分屏'

  return (
    <div
      aria-hidden="true"
      className="tab-drop-overlay"
      style={dropOverlayStyle(zone)}
    >
      <span className="tab-drop-overlay__label">{label}</span>
    </div>
  )
}

export interface PaneCardProps extends Omit<React.HTMLAttributes<HTMLDivElement>, 'children'> {
  active?: boolean
  singlePane?: boolean
  zoomed?: boolean
  isDragSource?: boolean
  dropZone?: PaneDropZone | null
  dropMode?: 'move' | 'open'
  surfaceClassName?: string
  children: React.ReactNode
}

// Orca-style floating rounded pane card over --app-canvas, with crisp hairline border,
// active focus highlight (suppressed when only one pane exists), and translucent drag-to-split overlay.
export function PaneCard({
  active = false,
  singlePane = false,
  zoomed = false,
  isDragSource = false,
  dropZone = null,
  dropMode = 'move',
  surfaceClassName,
  className,
  children,
  ...rest
}: PaneCardProps) {
  return (
    <div
      data-pane-card=""
      data-active-pane={active ? '' : undefined}
      data-single-pane={singlePane ? '' : undefined}
      data-pane-zoomed={zoomed ? '' : undefined}
      className={cn(
        'pane-card relative flex min-h-0 min-w-0 flex-col overflow-hidden',
        surfaceClassName ?? 'bg-card',
        isDragSource && 'opacity-50',
        className,
      )}
      {...rest}
    >
      {children}
      {dropZone && <TabDropOverlay zone={dropZone} mode={dropMode} />}
    </div>
  )
}
