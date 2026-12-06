import type { DropZone } from './types'

export const KORE_TAB_MIME = 'application/x-kore-tab'
export const KORE_SESSION_MIME = 'application/x-kore-session'

export interface TabDragPayload {
  tabId: string
  fromGroupId: string
}

export interface SessionDragPayload {
  node_ip: string
  name: string
  label?: string
  node?: string
  writable: boolean
  provider?: string
  runtime?: string
  preferredKind?: 'chat' | 'terminal'
}

export function isKoreDragEvent(dt: DataTransfer | null): boolean {
  if (!dt) return false
  const types = Array.from(dt.types || [])
  return types.includes(KORE_TAB_MIME) || types.includes(KORE_SESSION_MIME)
}

export function computeDropZone(clientX: number, clientY: number, rect: DOMRect): DropZone {
  if (rect.width <= 0 || rect.height <= 0) return 'center'
  const rx = (clientX - rect.left) / rect.width
  const ry = (clientY - rect.top) / rect.height
  const EDGE = 0.25
  const distLeft = rx
  const distRight = 1 - rx
  const distTop = ry
  const distBottom = 1 - ry
  const minDist = Math.min(distLeft, distRight, distTop, distBottom)
  if (minDist > EDGE) return 'center'
  if (minDist === distLeft) return 'left'
  if (minDist === distRight) return 'right'
  if (minDist === distTop) return 'top'
  return 'bottom'
}
