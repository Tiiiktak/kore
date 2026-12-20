import { useRef, useState } from 'react'
import { ArrowDownToLine, GripHorizontal, LayoutPanelLeft, Minus, Server, WifiOff, X } from 'lucide-react'
import { resolveBlockHostStatus, type BlockRuntimeMeta, type ObjectModelState } from '@/core/objectModel'
import type { LayerView, Rect } from '@/core/protocol'
import { appStore } from '@/core/store'
import type { ActivityRecord, PaneTab, SessionBlock } from '@/core/types'
import { clamp, cn } from '@/core/utils'
import { PaneLeaf } from '@/components/stage/PaneLeaf'

const MIN_W = 0.2
const MIN_H = 0.2

type ResizeDir = 'n' | 's' | 'e' | 'w' | 'ne' | 'nw' | 'se' | 'sw'

const RESIZE_HANDLES: Array<{ dir: ResizeDir; className: string; label: string }> = [
  { dir: 'n', className: 'inset-x-2.5 top-0 h-1.5 cursor-ns-resize', label: '向上调整高度' },
  { dir: 's', className: 'inset-x-2.5 bottom-0 h-1.5 cursor-ns-resize', label: '向下调整高度' },
  { dir: 'w', className: 'inset-y-2.5 left-0 w-1.5 cursor-ew-resize', label: '向左调整宽度' },
  { dir: 'e', className: 'inset-y-2.5 right-0 w-1.5 cursor-ew-resize', label: '向右调整宽度' },
  { dir: 'nw', className: 'top-0 left-0 size-3 cursor-nwse-resize', label: '左上角调整大小' },
  { dir: 'ne', className: 'top-0 right-0 size-3 cursor-nesw-resize', label: '右上角调整大小' },
  { dir: 'sw', className: 'bottom-0 left-0 size-3 cursor-nesw-resize', label: '左下角调整大小' },
  { dir: 'se', className: 'right-0 bottom-0 size-3.5 cursor-nwse-resize', label: '右下角调整大小' },
]

export function computeResizedBounds(origin: Rect, dir: ResizeDir, dx: number, dy: number): Rect {
  let [x, y, w, h] = origin
  const right = x + w
  const bottom = y + h

  if (dir.includes('e')) {
    w = clamp(w + dx, MIN_W, Math.max(MIN_W, 1 - x))
  }
  if (dir.includes('s')) {
    h = clamp(h + dy, MIN_H, Math.max(MIN_H, 1 - y))
  }
  if (dir.includes('w')) {
    const nextX = clamp(x + dx, 0, Math.max(0, right - MIN_W))
    w = right - nextX
    x = nextX
  }
  if (dir.includes('n')) {
    const nextY = clamp(y + dy, 0, Math.max(0, bottom - MIN_H))
    h = bottom - nextY
    y = nextY
  }
  return [x, y, w, h]
}

export function FloatingLayerCard({
  sessionId,
  layer,
  zIndex,
  stageRef,
  focusedBlockId,
  multiHost,
  model,
  sessionMap,
  activityMap,
  blockMetaMap,
  reloadKeys,
  onReload,
  onOpenShare,
  renderFiles,
  renderBrowser,
}: {
  sessionId: string
  layer: LayerView
  zIndex: number
  stageRef: React.RefObject<HTMLDivElement | null>
  focusedBlockId: string | null
  multiHost: boolean
  model: Pick<ObjectModelState, 'hosts' | 'hostReachability' | 'serverStatus'>
  sessionMap: Map<string, SessionBlock>
  activityMap: Map<string, ActivityRecord>
  blockMetaMap: Record<string, BlockRuntimeMeta>
  reloadKeys: Record<string, number>
  onReload: (id: string) => void
  onOpenShare: (s: SessionBlock) => void
  renderFiles: (tab: Extract<PaneTab, { kind: 'files' }>) => React.ReactNode
  renderBrowser: (tab: Extract<PaneTab, { kind: 'browser' }>) => React.ReactNode
}) {
  const [dragging, setDragging] = useState(false)
  const latestBoundsRef = useRef<Rect>(layer.bounds)
  latestBoundsRef.current = layer.bounds

  const primaryBlock = layer.blocks[0]
  if (!primaryBlock) return null

  const meta = blockMetaMap[primaryBlock.block_id]
  const hostStatus = resolveBlockHostStatus(primaryBlock, model)
  const liveSession =
    Array.from(sessionMap.values()).find(
      (s) => s.entity_id === primaryBlock.block_id || s.name === primaryBlock.block_id,
    ) ?? null
  const tab: Extract<PaneTab, { kind: 'terminal' }> = {
    id: `pane-${primaryBlock.block_id}`,
    kind: 'terminal',
    node_ip: liveSession?.node_ip ?? '',
    name: liveSession?.name ?? primaryBlock.block_id,
    entity_id: primaryBlock.block_id,
    cwd: meta?.pwd || liveSession?.live_cwd || liveSession?.cwd || '',
    label: meta?.title || primaryBlock.label || primaryBlock.block_id.slice(0, 12),
    provider: liveSession?.detected_provider || liveSession?.provider,
  }

  const [bx, by, bw, bh] = layer.bounds
  const isFocused = focusedBlockId === primaryBlock.block_id

  const startMove = (e: React.PointerEvent<HTMLDivElement>) => {
    if (e.button !== 0) return
    e.preventDefault()
    const stageRect = stageRef.current?.getBoundingClientRect()
    if (!stageRect || stageRect.width < 10 || stageRect.height < 10) return

    const startX = e.clientX
    const startY = e.clientY
    const [ox, oy, ow, oh] = layer.bounds
    setDragging(true)
    void appStore.raiseLayer(sessionId, layer.layer_id)

    const onMove = (ev: PointerEvent) => {
      const dx = (ev.clientX - startX) / stageRect.width
      const dy = (ev.clientY - startY) / stageRect.height
      const nx = clamp(ox + dx, 0, Math.max(0, 1 - ow))
      const ny = clamp(oy + dy, 0, Math.max(0, 1 - oh))
      const next: Rect = [nx, ny, ow, oh]
      latestBoundsRef.current = next
      void appStore.resizeLayer(sessionId, layer.layer_id, next, false)
    }

    const onUp = () => {
      setDragging(false)
      window.removeEventListener('pointermove', onMove)
      window.removeEventListener('pointerup', onUp)
      void appStore.resizeLayer(sessionId, layer.layer_id, latestBoundsRef.current, true)
    }

    window.addEventListener('pointermove', onMove)
    window.addEventListener('pointerup', onUp)
  }

  const startResize = (dir: ResizeDir) => (e: React.PointerEvent<HTMLDivElement>) => {
    if (e.button !== 0) return
    e.preventDefault()
    e.stopPropagation()
    const stageRect = stageRef.current?.getBoundingClientRect()
    if (!stageRect || stageRect.width < 10 || stageRect.height < 10) return

    const startX = e.clientX
    const startY = e.clientY
    const origin: Rect = [...layer.bounds] as Rect
    setDragging(true)
    void appStore.raiseLayer(sessionId, layer.layer_id)

    const onMove = (ev: PointerEvent) => {
      const dx = (ev.clientX - startX) / stageRect.width
      const dy = (ev.clientY - startY) / stageRect.height
      const next = computeResizedBounds(origin, dir, dx, dy)
      latestBoundsRef.current = next
      void appStore.resizeLayer(sessionId, layer.layer_id, next, false)
    }

    const onUp = () => {
      setDragging(false)
      window.removeEventListener('pointermove', onMove)
      window.removeEventListener('pointerup', onUp)
      void appStore.resizeLayer(sessionId, layer.layer_id, latestBoundsRef.current, true)
    }

    window.addEventListener('pointermove', onMove)
    window.addEventListener('pointerup', onUp)
  }

  return (
    <div
      data-floating-layer={layer.layer_id}
      onPointerDownCapture={() => {
        void appStore.raiseLayer(sessionId, layer.layer_id)
        if (!isFocused) void appStore.focusBlock(sessionId, primaryBlock.block_id)
      }}
      style={{
        left: `${bx * 100}%`,
        top: `${by * 100}%`,
        width: `${bw * 100}%`,
        height: `${bh * 100}%`,
        zIndex,
      }}
      className={cn(
        'bg-[var(--app-canvas)] absolute flex flex-col overflow-hidden rounded-[12px] border shadow-2xl transition-shadow',
        isFocused
          ? 'border-[var(--pane-card-border-active)]'
          : 'border-[var(--pane-card-border)]',
        dragging && 'select-none',
      )}
    >
      {/* Draggable Floating Card Bar */}
      <div
        onPointerDown={startMove}
        className="border-border/70 bg-popover/90 flex h-7 shrink-0 cursor-grab items-center justify-between gap-2 border-b px-2 select-none active:cursor-grabbing"
      >
        <div className="text-muted-foreground flex min-w-0 items-center gap-1.5 text-[11px]">
          <GripHorizontal className="size-3.5 shrink-0 opacity-65" />
          <span className="text-foreground/90 truncate font-medium">{tab.label}</span>
          <span className="bg-foreground/[0.06] shrink-0 rounded-full px-1.5 py-0.2 font-mono text-[9.5px]">
            浮动
          </span>
          {hostStatus.hostLabel && (
            <span
              className={cn(
                'inline-flex shrink-0 items-center gap-0.5 rounded-full px-1.5 py-0.2 font-mono text-[9.5px]',
                hostStatus.reachable
                  ? 'bg-[var(--info-bg)] text-[var(--info)]'
                  : 'bg-[var(--bad-bg)] text-[var(--bad)]',
              )}
            >
              {hostStatus.reachable ? <Server className="size-2.5" /> : <WifiOff className="size-2.5" />}
              <span className="max-w-[72px] truncate">{hostStatus.hostLabel}</span>
            </span>
          )}
        </div>
        <div
          className="flex shrink-0 items-center gap-0.5"
          onPointerDown={(e) => e.stopPropagation()}
        >
          <button
            type="button"
            title="置底（下移层级）"
            aria-label="下移浮动层"
            onClick={() => void appStore.lowerLayer(sessionId, layer.layer_id)}
            className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground flex size-5.5 items-center justify-center rounded-full transition-colors cursor-pointer"
          >
            <ArrowDownToLine className="size-3" />
          </button>
          <button
            type="button"
            title="最小化浮动窗"
            aria-label="最小化浮动窗"
            onClick={() => void appStore.setLayerState(sessionId, layer.layer_id, 'minimized')}
            className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground flex size-5.5 items-center justify-center rounded-full transition-colors cursor-pointer"
          >
            <Minus className="size-3" />
          </button>
          <button
            type="button"
            title="停靠回平铺层"
            aria-label="停靠回平铺层"
            onClick={() => void appStore.unfloatBlock(sessionId, primaryBlock.block_id)}
            className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground flex size-5.5 items-center justify-center rounded-full transition-colors cursor-pointer"
          >
            <LayoutPanelLeft className="size-3" />
          </button>
          <button
            type="button"
            title="关闭浮动窗"
            aria-label="关闭浮动窗"
            onClick={() => void appStore.closeLayer(sessionId, layer.layer_id)}
            className="text-muted-foreground hover:bg-[var(--bad-bg)] hover:text-[var(--bad)] flex size-5.5 items-center justify-center rounded-full transition-colors cursor-pointer"
          >
            <X className="size-3" />
          </button>
        </div>
      </div>

      {/* Embedded PaneLeaf */}
      <div className="relative flex min-h-0 flex-1 overflow-hidden p-1 pt-0">
        <PaneLeaf
          tab={tab}
          v21SessionId={sessionId}
          v21BlockId={primaryBlock.block_id}
          v21LayerKind="floating"
          blockMeta={meta}
          remoteHostLabel={hostStatus.hostLabel}
          blockReachable={hostStatus.reachable}
          focused={isFocused}
          visible
          zoomed={false}
          otherZoomed={false}
          paneCount={2}
          compactHeader
          mobile={false}
          multiHost={multiHost}
          session={liveSession}
          activity={liveSession ? activityMap.get(`${liveSession.node_ip}/${liveSession.name}`) : undefined}
          reloadKey={reloadKeys[tab.id] ?? 0}
          onReload={() => onReload(tab.id)}
          onOpenShare={onOpenShare}
          renderFiles={renderFiles}
          renderBrowser={renderBrowser}
        />
      </div>

      {/* 8-direction edge & corner resize handles */}
      {RESIZE_HANDLES.map((h) => (
        <div
          key={h.dir}
          role="separator"
          aria-label={h.label}
          data-resize-dir={h.dir}
          onPointerDown={startResize(h.dir)}
          className={cn('absolute z-30 touch-none', h.className)}
        />
      ))}
    </div>
  )
}
