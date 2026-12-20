import { useRef, useState } from 'react'
import { Layers, RotateCcw, X } from 'lucide-react'
import {
  collectLayoutBlockIds,
  getFloatingLayers,
  getTiledLayer,
  type BlockRuntimeMeta,
  type UndoCloseBanner,
} from '@/core/objectModel'
import type { BlockView, ViewLayoutNode, WindowView } from '@/core/protocol'
import { appStore } from '@/core/store'
import type { ActivityRecord, PaneTab, SessionBlock } from '@/core/types'
import { clamp, cn } from '@/core/utils'
import { FloatingLayerCard } from '@/components/stage/FloatingLayerCard'
import { PaneLeaf } from '@/components/stage/PaneLeaf'

function firstBlockId(node: ViewLayoutNode | null | undefined): string | null {
  if (!node) return null
  if (node.block_id) return node.block_id
  return node.split ? firstBlockId(node.split.before) ?? firstBlockId(node.split.after) : null
}

export function V21WindowStage({
  sessionId,
  windowView,
  sidebarOpen,
  multiHost,
  sessionMap,
  activityMap,
  blockMetaMap,
  undoBanner,
  reloadKeys,
  onReload,
  onOpenShare,
  renderFiles,
  renderBrowser,
}: {
  sessionId: string
  windowView: WindowView
  sidebarOpen: boolean
  multiHost: boolean
  sessionMap: Map<string, SessionBlock>
  activityMap: Map<string, ActivityRecord>
  blockMetaMap: Record<string, BlockRuntimeMeta>
  undoBanner: UndoCloseBanner | null
  reloadKeys: Record<string, number>
  onReload: (paneId: string) => void
  onOpenShare: (s: SessionBlock) => void
  renderFiles: (tab: Extract<PaneTab, { kind: 'files' }>) => React.ReactNode
  renderBrowser: (tab: Extract<PaneTab, { kind: 'browser' }>) => React.ReactNode
}) {
  const stageRef = useRef<HTMLDivElement>(null)
  const [draggingSplitId, setDraggingSplitId] = useState<string | null>(null)

  const tiledLayer = getTiledLayer(windowView)
  const floatingLayers = getFloatingLayers(windowView)
  const visibleFloats = floatingLayers.filter((l) => l.state !== 'minimized')
  const minimizedFloats = floatingLayers.filter((l) => l.state === 'minimized')

  const blockById = new Map<string, BlockView>()
  for (const layer of windowView.layers) {
    for (const b of layer.blocks) blockById.set(b.block_id, b)
  }

  const sessionByEntity = new Map<string, SessionBlock>()
  for (const s of sessionMap.values()) {
    if (s.entity_id) sessionByEntity.set(s.entity_id, s)
    sessionByEntity.set(s.name, s)
  }

  const tiledBlockIds = collectLayoutBlockIds(tiledLayer?.layout)
  const zoomedBlockId = windowView.zoomed_block_id || windowView.tiled_zoomed_block_id || null
  const topLeftBlockId = zoomedBlockId || firstBlockId(tiledLayer?.layout)

  return (
    <div ref={stageRef} data-v21-window={windowView.window_id} className="relative flex size-full min-h-0 min-w-0 flex-col">
      {/* Tiled Layer */}
      {tiledLayer?.layout ? (
        <div className="relative flex min-h-0 min-w-0 flex-1">
          <V21SplitNodeView
            node={tiledLayer.layout}
            sessionId={sessionId}
            windowId={windowView.window_id}
            focusedBlockId={windowView.focused_block_id ?? null}
            zoomedBlockId={zoomedBlockId}
            topLeftBlockId={topLeftBlockId}
            paneCount={tiledBlockIds.length}
            sidebarOpen={sidebarOpen}
            inLowerSplit={false}
            multiHost={multiHost}
            blockById={blockById}
            sessionByEntity={sessionByEntity}
            activityMap={activityMap}
            blockMetaMap={blockMetaMap}
            reloadKeys={reloadKeys}
            draggingSplitId={draggingSplitId}
            onDraggingChange={setDraggingSplitId}
            onReload={onReload}
            onOpenShare={onOpenShare}
            renderFiles={renderFiles}
            renderBrowser={renderBrowser}
          />
        </div>
      ) : (
        <div className="text-muted-foreground flex flex-1 items-center justify-center text-xs">
          当前平铺层为空
        </div>
      )}

      {/* Floating Layers (strictly scoped to this active window) */}
      {visibleFloats.map((layer, idx) => (
        <FloatingLayerCard
          key={layer.layer_id}
          sessionId={sessionId}
          layer={layer}
          zIndex={30 + idx}
          stageRef={stageRef}
          focusedBlockId={windowView.focused_block_id ?? null}
          multiHost={multiHost}
          sessionMap={sessionMap}
          activityMap={activityMap}
          blockMetaMap={blockMetaMap}
          reloadKeys={reloadKeys}
          onReload={onReload}
          onOpenShare={onOpenShare}
          renderFiles={renderFiles}
          renderBrowser={renderBrowser}
        />
      ))}

      {/* Minimized Floating Layers Dock */}
      {minimizedFloats.length > 0 && (
        <div className="pointer-events-auto absolute right-3 bottom-3 z-40 flex flex-wrap items-center gap-1.5">
          {minimizedFloats.map((layer) => {
            const b = layer.blocks[0]
            const title = (b && (blockMetaMap[b.block_id]?.title || b.label)) || '浮动终端'
            return (
              <button
                key={layer.layer_id}
                type="button"
                onClick={() => void appStore.setLayerState(sessionId, layer.layer_id, 'normal', true)}
                className="border-border bg-popover/95 text-popover-foreground hover:bg-accent inline-flex h-7 items-center gap-1.5 rounded-full border px-2.5 text-[11.5px] font-medium shadow-lg backdrop-blur-md transition-colors"
              >
                <Layers className="size-3 text-[var(--info)]" />
                <span className="max-w-[120px] truncate">{title}</span>
              </button>
            )
          })}
        </div>
      )}

      {/* Undo-Close Banner */}
      {undoBanner && (
        <div className="pointer-events-none absolute inset-x-0 bottom-3 z-40 flex justify-center px-3">
          <div
            role="status"
            aria-live="polite"
            className="border-border bg-popover/95 text-popover-foreground pointer-events-auto inline-flex items-center gap-2 rounded-full border py-1 pr-1.5 pl-3 text-[12px] shadow-xl backdrop-blur-md"
          >
            <span className="text-muted-foreground">
              已关闭「<span className="text-foreground font-medium">{undoBanner.label}</span>」
            </span>
            <button
              type="button"
              onClick={() => void appStore.undoClose()}
              className="bg-primary text-primary-foreground hover:bg-primary/90 inline-flex h-6 items-center gap-1 rounded-full px-2.5 text-[11px] font-medium transition-colors"
            >
              <RotateCcw className="size-3" />
              <span>撤销</span>
              <span className="opacity-70 font-mono text-[10px]">⇧⌘Z</span>
            </button>
            <button
              type="button"
              onClick={() => appStore.dismissUndoBanner()}
              aria-label="忽略撤销提示"
              className="text-muted-foreground hover:text-foreground flex size-5.5 items-center justify-center rounded-full"
            >
              <X className="size-3" />
            </button>
          </div>
        </div>
      )}
    </div>
  )
}

function V21SplitNodeView({
  node,
  sessionId,
  windowId,
  focusedBlockId,
  zoomedBlockId,
  topLeftBlockId,
  paneCount,
  sidebarOpen,
  inLowerSplit,
  multiHost,
  blockById,
  sessionByEntity,
  activityMap,
  blockMetaMap,
  reloadKeys,
  draggingSplitId,
  onDraggingChange,
  onReload,
  onOpenShare,
  renderFiles,
  renderBrowser,
}: {
  node: ViewLayoutNode
  sessionId: string
  windowId: string
  focusedBlockId: string | null
  zoomedBlockId: string | null
  topLeftBlockId: string | null
  paneCount: number
  sidebarOpen: boolean
  inLowerSplit: boolean
  multiHost: boolean
  blockById: Map<string, BlockView>
  sessionByEntity: Map<string, SessionBlock>
  activityMap: Map<string, ActivityRecord>
  blockMetaMap: Record<string, BlockRuntimeMeta>
  reloadKeys: Record<string, number>
  draggingSplitId: string | null
  onDraggingChange: (id: string | null) => void
  onReload: (paneId: string) => void
  onOpenShare: (s: SessionBlock) => void
  renderFiles: (tab: Extract<PaneTab, { kind: 'files' }>) => React.ReactNode
  renderBrowser: (tab: Extract<PaneTab, { kind: 'browser' }>) => React.ReactNode
}) {
  const containerRef = useRef<HTMLDivElement>(null)
  const latestRatioRef = useRef(0.5)

  if (node.block_id) {
    const bid = node.block_id
    const block = blockById.get(bid)
    const live = sessionByEntity.get(bid) ?? null
    const meta = blockMetaMap[bid]
    const paneId = `pane-${bid}`
    const tab: Extract<PaneTab, { kind: 'terminal' }> = {
      id: paneId,
      kind: 'terminal',
      node_ip: live?.node_ip ?? '',
      name: live?.name ?? bid,
      entity_id: bid,
      cwd: meta?.pwd || live?.live_cwd || live?.cwd || '',
      label: meta?.title || block?.label || live?.title || bid.slice(0, 12),
      provider: live?.detected_provider || live?.provider,
      ephemeral: live?.ephemeral,
    }
    const zoomed = zoomedBlockId === bid
    const otherZoomed = Boolean(zoomedBlockId && zoomedBlockId !== bid)

    return (
      <PaneLeaf
        tab={tab}
        v21SessionId={sessionId}
        v21BlockId={bid}
        v21LayerKind="tiled"
        blockMeta={meta}
        focused={focusedBlockId === bid}
        visible={!otherZoomed}
        zoomed={zoomed}
        otherZoomed={otherZoomed}
        paneCount={paneCount}
        reserveLeftSpacer={!sidebarOpen && bid === topLeftBlockId}
        compactHeader={inLowerSplit && !zoomed}
        mobile={false}
        multiHost={multiHost}
        session={live}
        activity={live ? activityMap.get(`${live.node_ip}/${live.name}`) : undefined}
        reloadKey={reloadKeys[paneId] ?? 0}
        onReload={() => onReload(paneId)}
        onOpenShare={onOpenShare}
        renderFiles={renderFiles}
        renderBrowser={renderBrowser}
      />
    )
  }

  if (!node.split) return null
  const sp = node.split
  const isRow = sp.direction === 'horizontal'
  const ratio = clamp(sp.ratio || 0.5, 0.12, 0.88)
  latestRatioRef.current = ratio

  const startDrag = (e: React.PointerEvent<HTMLDivElement>) => {
    if (e.button !== 0) return
    e.preventDefault()
    const rect = containerRef.current?.getBoundingClientRect()
    if (!rect) return
    onDraggingChange(sp.split_id)

    const onMove = (ev: PointerEvent) => {
      const raw = isRow
        ? (ev.clientX - rect.left) / Math.max(1, rect.width)
        : (ev.clientY - rect.top) / Math.max(1, rect.height)
      const next = clamp(raw, 0.12, 0.88)
      latestRatioRef.current = next
      void appStore.resizeSplit(sessionId, windowId, sp.split_id, next, false)
    }
    const onUp = () => {
      onDraggingChange(null)
      window.removeEventListener('pointermove', onMove)
      window.removeEventListener('pointerup', onUp)
      void appStore.resizeSplit(sessionId, windowId, sp.split_id, latestRatioRef.current, true)
    }
    window.addEventListener('pointermove', onMove)
    window.addEventListener('pointerup', onUp)
  }

  const shared = {
    sessionId,
    windowId,
    focusedBlockId,
    zoomedBlockId,
    topLeftBlockId,
    paneCount,
    sidebarOpen,
    multiHost,
    blockById,
    sessionByEntity,
    activityMap,
    blockMetaMap,
    reloadKeys,
    draggingSplitId,
    onDraggingChange,
    onReload,
    onOpenShare,
    renderFiles,
    renderBrowser,
  }

  return (
    <div ref={containerRef} className={cn('flex min-h-0 min-w-0 flex-1', isRow ? 'flex-row' : 'flex-col')}>
      <div style={{ flexBasis: `${ratio * 100}%` }} className="flex min-h-0 min-w-0 shrink-0 grow-0">
        <V21SplitNodeView node={sp.before} inLowerSplit={inLowerSplit} {...shared} />
      </div>
      <div
        role="separator"
        aria-orientation={isRow ? 'vertical' : 'horizontal'}
        aria-label="调整分屏比例"
        data-on={draggingSplitId === sp.split_id ? '1' : undefined}
        title="拖拽调整分屏比例 · 双击均分"
        onPointerDown={startDrag}
        onDoubleClick={() => void appStore.resizeSplit(sessionId, windowId, sp.split_id, 0.5, true)}
        className={cn(
          'pane-divider relative shrink-0 touch-none select-none',
          isRow ? 'is-vertical' : 'is-horizontal',
        )}
      >
        <span className="pane-divider__pill" aria-hidden="true" />
      </div>
      <div style={{ flexBasis: `${(1 - ratio) * 100}%` }} className="flex min-h-0 min-w-0 flex-1">
        <V21SplitNodeView node={sp.after} inLowerSplit={inLowerSplit || !isRow} {...shared} />
      </div>
    </div>
  )
}
