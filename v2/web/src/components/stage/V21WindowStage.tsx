import { useRef, useState, type CSSProperties } from 'react'
import { Folder, Globe, Layers, Plus, RotateCcw, Terminal, X } from 'lucide-react'
import {
  collectLayoutBlockIds,
  getFloatingLayers,
  getTiledLayer,
  getWindowBlockIds,
  resolveBlockHostStatus,
  type BlockRuntimeMeta,
  type ObjectModelState,
  type UndoCloseBanner,
} from '@/core/objectModel'
import { resolvePanelKind, type BlockView, type PanelConfig, type ViewLayoutNode, type WindowView } from '@/core/protocol'
import { appStore } from '@/core/store'
import { useI18n } from '@/core/useI18n'
import type { ActivityRecord, PaneTab, SessionBlock } from '@/core/types'
import { clamp, cn } from '@/core/utils'
import { FloatingLayerCard } from '@/components/stage/FloatingLayerCard'
import { PaneLeaf } from '@/components/stage/PaneLeaf'
import { blockToPaneTab } from '@/components/stage/panelHelpers'

function firstBlockId(node: ViewLayoutNode | null | undefined): string | null {
  if (!node) return null
  if (node.block_id) return node.block_id
  return node.split ? firstBlockId(node.split.before) ?? firstBlockId(node.split.after) : null
}

export function V21WindowStage({
  sessionId,
  windowView,
  model,
  mobile = false,
  mobileHasAlert = null,
  sidebarOpen,
  multiHost,
  sessionMap,
  activityMap,
  blockMetaMap,
  undoBanner,
  reloadKeys,
  onReload,
  onOpenMobileMenu,
  onOpenSettings,
  onOpenShare,
  renderFiles,
  renderBrowser,
}: {
  sessionId: string
  windowView: WindowView
  model: Pick<ObjectModelState, 'hosts' | 'hostReachability' | 'serverStatus'>
  mobile?: boolean
  mobileHasAlert?: 'waiting' | 'done' | null
  sidebarOpen: boolean
  multiHost: boolean
  sessionMap: Map<string, SessionBlock>
  activityMap: Map<string, ActivityRecord>
  blockMetaMap: Record<string, BlockRuntimeMeta>
  undoBanner: UndoCloseBanner | null
  reloadKeys: Record<string, number>
  onReload: (paneId: string) => void
  onOpenMobileMenu?: () => void
  onOpenSettings?: () => void
  onOpenShare: (s: SessionBlock) => void
  renderFiles: (
    tab: Extract<PaneTab, { kind: 'files' }>,
    onConfigChange?: (patch: PanelConfig) => void,
  ) => React.ReactNode
  renderBrowser: (
    tab: Extract<PaneTab, { kind: 'browser' }>,
    onConfigChange?: (patch: PanelConfig) => void,
    blockId?: string,
  ) => React.ReactNode
}) {
  const { t } = useI18n()
  const stageRef = useRef<HTMLDivElement>(null)
  const [draggingSplitId, setDraggingSplitId] = useState<string | null>(null)

  const tiledLayer = getTiledLayer(windowView)
  const floatingLayers = getFloatingLayers(windowView)
  const visibleFloats = floatingLayers.filter((l) => l.state !== 'minimized')
  const minimizedFloats = floatingLayers.filter((l) => l.state === 'minimized')

  const blockById = new Map<string, BlockView>()
  const blockLayerKind = new Map<string, 'tiled' | 'floating'>()
  for (const layer of windowView.layers) {
    for (const b of layer.blocks) {
      blockById.set(b.block_id, b)
      blockLayerKind.set(b.block_id, layer.kind)
    }
  }

  const sessionByEntity = new Map<string, SessionBlock>()
  for (const s of sessionMap.values()) {
    if (s.entity_id) sessionByEntity.set(s.entity_id, s)
    sessionByEntity.set(s.name, s)
  }

  const undoOverlay = undoBanner && (
    <div
      className={cn(
        'pointer-events-none absolute inset-x-0 z-40 flex justify-center px-3',
        // Mobile keeps the bottom edge for MobileKeyDock + block switcher bar.
        mobile ? 'top-[calc(env(safe-area-inset-top,0px)+60px)]' : 'bottom-3',
      )}
    >
      <div
        role="status"
        aria-live="polite"
        className="border-border bg-popover/95 text-popover-foreground pointer-events-auto inline-flex items-center gap-2 rounded-full border py-1 pr-1.5 pl-3 text-[12px] shadow-xl backdrop-blur-md"
      >
        <span className="text-muted-foreground">
          {t('stage.undoClosed', { label: undoBanner.label })}
        </span>
        <button
          type="button"
          onClick={() => void appStore.undoClose()}
          className="bg-primary text-primary-foreground hover:bg-primary/90 inline-flex h-6 items-center gap-1 rounded-full px-2.5 text-[11px] font-medium transition-colors cursor-pointer"
        >
          <RotateCcw className="size-3" />
          <span>{t('stage.undo')}</span>
          <span className="opacity-70 font-mono text-[10px]">⇧⌘Z</span>
        </button>
        <button
          type="button"
          onClick={() => appStore.dismissUndoBanner()}
          aria-label={t('stage.dismissUndo')}
          className="text-muted-foreground hover:text-foreground flex size-5.5 items-center justify-center rounded-full cursor-pointer"
        >
          <X className="size-3" />
        </button>
      </div>
    </div>
  )

  // Mobile native v2.1 stage: full-screen focused block + bottom pane/layer switcher bar
  if (mobile) {
    const allBlockIds = getWindowBlockIds(windowView)
    const activeBlockId =
      (windowView.focused_block_id && blockById.has(windowView.focused_block_id)
        ? windowView.focused_block_id
        : allBlockIds[0]) ?? null
    const activeBlock = activeBlockId ? blockById.get(activeBlockId) : undefined
    const live = activeBlockId ? sessionByEntity.get(activeBlockId) ?? null : null
    const meta = activeBlockId ? blockMetaMap[activeBlockId] : undefined
    const hostStatus = resolveBlockHostStatus(activeBlock, model)
    const paneId = activeBlockId ? `pane-${activeBlockId}` : 'pane-empty'
    const resolved = activeBlockId
      ? blockToPaneTab({ block: activeBlock, blockId: activeBlockId, live, meta })
      : null
    const tab = resolved?.tab ?? null

    return (
      <div
        ref={stageRef}
        data-v21-window={windowView.window_id}
        data-v21-mobile="true"
        style={
          allBlockIds.length > 1
            ? ({ '--kb-safe-bottom': '0px' } as CSSProperties)
            : undefined
        }
        className="relative flex size-full min-h-0 min-w-0 flex-col overflow-hidden"
      >
        <div className="relative flex min-h-0 flex-1 overflow-hidden">
          {tab && activeBlockId ? (
            <PaneLeaf
              tab={tab}
              v21SessionId={sessionId}
              v21BlockId={activeBlockId}
              v21LayerKind={blockLayerKind.get(activeBlockId) ?? 'tiled'}
              v21Flavor={activeBlock?.flavor}
              blockMeta={meta}
              remoteHostLabel={hostStatus.hostLabel}
              blockReachable={hostStatus.reachable}
              focused
              visible
              zoomed={false}
              otherZoomed={false}
              paneCount={allBlockIds.length}
              mobile
              mobileHasAlert={mobileHasAlert}
              multiHost={multiHost}
              session={tab.kind === 'terminal' ? live : null}
              activity={tab.kind === 'terminal' && live ? activityMap.get(`${live.node_ip}/${live.name}`) : undefined}
              reloadKey={reloadKeys[paneId] ?? 0}
              onReload={() => onReload(paneId)}
              onPanelConfigChange={(cfg) => void appStore.setBlockConfig(sessionId, activeBlockId, cfg, true)}
              onOpenMobileMenu={onOpenMobileMenu}
              onOpenSettings={onOpenSettings}
              onOpenShare={onOpenShare}
              renderFiles={renderFiles}
              renderBrowser={renderBrowser}
            />
          ) : (
            <div className="text-muted-foreground flex flex-1 items-center justify-center text-xs">
              {t('stage.emptyWindow')}
            </div>
          )}
        </div>

        {allBlockIds.length > 1 && (
          <div className="kore-mobile-glass border-border/70 safe-bottom flex min-h-[44px] shrink-0 items-center gap-1.5 overflow-x-auto border-t px-2 pt-1 [scrollbar-width:none] [&::-webkit-scrollbar]:hidden dark:border-white/[0.08]">
            {allBlockIds.map((bid, idx) => {
              const blk = blockById.get(bid)
              const m = blockMetaMap[bid]
              const isFloat = blockLayerKind.get(bid) === 'floating'
              const kind = resolvePanelKind(blk)
              const label =
                kind === 'file'
                  ? blk?.label?.trim() || (typeof blk?.panel_config?.path === 'string' ? blk.panel_config.path : t('flavor.file'))
                  : kind === 'browser'
                    ? blk?.label?.trim() || (typeof blk?.panel_config?.url === 'string' ? blk.panel_config.url : t('flavor.browser'))
                    : m?.title?.trim() || blk?.label?.trim() || `${t('hierarchy.panel')} ${idx + 1}`
              return (
                <button
                  key={bid}
                  type="button"
                  onClick={() => void appStore.focusBlock(sessionId, bid)}
                  className={cn(
                    'inline-flex h-10 shrink-0 items-center gap-1.5 rounded-lg px-3 text-xs transition-colors',
                    bid === activeBlockId
                      ? 'bg-accent text-foreground font-medium'
                      : 'text-muted-foreground hover:text-foreground',
                  )}
                >
                  {kind === 'file' ? (
                    <Folder className="size-3 text-[var(--claude)]" />
                  ) : kind === 'browser' ? (
                    <Globe className="size-3 text-[var(--info)]" />
                  ) : (
                    <Terminal className="size-3 opacity-75" />
                  )}
                  {isFloat && <Layers className="size-3 text-[var(--info)]" />}
                  <span className="max-w-[140px] truncate">{label}</span>
                </button>
              )
            })}
          </div>
        )}

        {undoOverlay}
      </div>
    )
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
            model={model}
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
          {t('stage.emptyTiled')}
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
          model={model}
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
            const title = (b && (blockMetaMap[b.block_id]?.title || b.label)) || t('stage.floatingFallback')
            return (
              <button
                key={layer.layer_id}
                type="button"
                onClick={() => void appStore.setLayerState(sessionId, layer.layer_id, 'normal', true)}
                className="border-border bg-popover/95 text-popover-foreground hover:bg-accent inline-flex h-7 items-center gap-1.5 rounded-full border px-2.5 text-[11.5px] font-medium shadow-lg backdrop-blur-md transition-colors cursor-pointer"
              >
                <Layers className="size-3 text-[var(--info)]" />
                <span className="max-w-[120px] truncate">{title}</span>
              </button>
            )
          })}
          <button
            type="button"
            title={t('stage.newFloatingPanel')}
            aria-label={t('stage.newFloatingPanel')}
            onClick={() => void appStore.createFloatingLayer({ sessionId, windowId: windowView.window_id })}
            className="border-border bg-popover/95 text-muted-foreground hover:bg-accent hover:text-foreground inline-flex size-7 items-center justify-center rounded-full border shadow-lg backdrop-blur-md transition-colors cursor-pointer"
          >
            <Plus className="size-3.5" />
          </button>
        </div>
      )}

      {undoOverlay}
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
  model,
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
  model: Pick<ObjectModelState, 'hosts' | 'hostReachability' | 'serverStatus'>
  blockById: Map<string, BlockView>
  sessionByEntity: Map<string, SessionBlock>
  activityMap: Map<string, ActivityRecord>
  blockMetaMap: Record<string, BlockRuntimeMeta>
  reloadKeys: Record<string, number>
  draggingSplitId: string | null
  onDraggingChange: (id: string | null) => void
  onReload: (paneId: string) => void
  onOpenShare: (s: SessionBlock) => void
  renderFiles: (
    tab: Extract<PaneTab, { kind: 'files' }>,
    onConfigChange?: (patch: PanelConfig) => void,
  ) => React.ReactNode
  renderBrowser: (
    tab: Extract<PaneTab, { kind: 'browser' }>,
    onConfigChange?: (patch: PanelConfig) => void,
    blockId?: string,
  ) => React.ReactNode
}) {
  const { t } = useI18n()
  const containerRef = useRef<HTMLDivElement>(null)
  const latestRatioRef = useRef(0.5)

  if (node.block_id) {
    const bid = node.block_id
    const block = blockById.get(bid)
    const live = sessionByEntity.get(bid) ?? null
    const meta = blockMetaMap[bid]
    const hostStatus = resolveBlockHostStatus(block, model)
    const paneId = `pane-${bid}`
    const { tab } = blockToPaneTab({ block, blockId: bid, live, meta })
    const zoomed = zoomedBlockId === bid
    const otherZoomed = Boolean(zoomedBlockId && zoomedBlockId !== bid)

    return (
      <PaneLeaf
        tab={tab}
        v21SessionId={sessionId}
        v21BlockId={bid}
        v21LayerKind="tiled"
        v21Flavor={block?.flavor}
        blockMeta={meta}
        remoteHostLabel={hostStatus.hostLabel}
        blockReachable={hostStatus.reachable}
        focused={focusedBlockId === bid}
        visible={!otherZoomed}
        zoomed={zoomed}
        otherZoomed={otherZoomed}
        paneCount={paneCount}
        reserveLeftSpacer={!sidebarOpen && bid === topLeftBlockId}
        compactHeader={inLowerSplit && !zoomed}
        mobile={false}
        multiHost={multiHost}
        session={tab.kind === 'terminal' ? live : null}
        activity={tab.kind === 'terminal' && live ? activityMap.get(`${live.node_ip}/${live.name}`) : undefined}
        reloadKey={reloadKeys[paneId] ?? 0}
        onReload={() => onReload(paneId)}
        onPanelConfigChange={(cfg) => void appStore.setBlockConfig(sessionId, bid, cfg, true)}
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
    model,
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
        aria-label={t('stage.resizeSplit')}
        data-on={draggingSplitId === sp.split_id ? '1' : undefined}
        title={t('stage.resizeSplitHint')}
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
