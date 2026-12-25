import { useEffect, useMemo, useRef, useState, type CSSProperties } from 'react'
import { getActiveSessionView, getActiveWindowView } from '@/core/objectModel'
import type { PanelConfig } from '@/core/protocol'
import { useI18n } from '@/core/useI18n'
import { appStore, useAppStore } from '@/core/store'
import type { ActivityRecord, PaneTab, SessionBlock, UiSplitNode, Workspace } from '@/core/types'
import { cn, collectPaneIds } from '@/core/utils'
import { basenameOf, humanSessionTitle } from '@/components/shell/helpers'
import { PaneLeaf } from '@/components/stage/PaneLeaf'
import { SplitPaneLanding } from '@/components/stage/SplitPaneLanding'
import { V21WindowStage } from '@/components/stage/V21WindowStage'

const MAX_MOUNTED_WORKSPACES = 6

function findTopLeftPaneId(node: UiSplitNode): string {
  return node.type === 'pane' ? node.paneId : findTopLeftPaneId(node.a)
}

export function SplitStage({
  mobile,
  sidebarOpen,
  mobileHasAlert = null,
  onOpenMobileMenu,
  onOpenSettings,
  onOpenShare,
  renderFiles,
  renderBrowser,
}: {
  mobile: boolean
  sidebarOpen: boolean
  mobileHasAlert?: 'waiting' | 'done' | null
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
  const snap = useAppStore()
  const { t } = useI18n()
  const [mountedIds, setMountedIds] = useState<string[]>([])
  const [reloadKeys, setReloadKeys] = useState<Record<string, number>>({})
  const [draggingId, setDraggingId] = useState<string | null>(null)

  useEffect(() => {
    const activeId = snap.activeWorkspaceId
    const validIds = new Set(snap.workspaces.map((w) => w.id))
    setMountedIds((prev) => {
      const cleaned = prev.filter((id) => validIds.has(id))
      if (!activeId || !validIds.has(activeId)) return cleaned
      return [activeId, ...cleaned.filter((id) => id !== activeId)].slice(0, MAX_MOUNTED_WORKSPACES)
    })
  }, [snap.activeWorkspaceId, snap.workspaces])

  const sessionMap = useMemo(() => {
    const map = new Map<string, SessionBlock>()
    for (const s of snap.roster?.sessions ?? []) map.set(`${s.node_ip}/${s.name}`, s)
    return map
  }, [snap.roster?.sessions])

  const activityMap = useMemo(() => {
    const map = new Map<string, ActivityRecord>()
    for (const a of snap.activities) {
      const k = a.session_key || `${a.node_ip}/${a.name}`
      const prev = map.get(k)
      if (!prev || a.updated_at > prev.updated_at) map.set(k, a)
    }
    return map
  }, [snap.activities])

  const multiHost = (snap.roster?.nodes ?? []).length > 1
  const activeWs = snap.workspaces.find((w) => w.id === snap.activeWorkspaceId)
  const activeV21Session = getActiveSessionView(snap.model)
  const activeV21Window = getActiveWindowView(snap.model)
  const useV21Stage = Boolean(
    snap.mainView === 'workspace' &&
      activeV21Session &&
      activeV21Window,
  )
  const hasActivePanes = Boolean(activeWs && Object.keys(activeWs.panes).length > 0) || useV21Stage

  const mountedWorkspaces = useMemo(() => {
    const byId = new Map(snap.workspaces.map((w) => [w.id, w]))
    return mountedIds
      .map((id) => byId.get(id))
      .filter((w): w is Workspace => Boolean(w && Object.keys(w.panes).length > 0))
  }, [mountedIds, snap.workspaces])

  const bumpReload = (paneId: string) =>
    setReloadKeys((m) => ({ ...m, [paneId]: (m[paneId] ?? 0) + 1 }))

  if (mobile) {
    if (useV21Stage && activeV21Session && activeV21Window) {
      return (
        <div className="bg-[var(--app-canvas)] absolute inset-0 flex flex-col overflow-hidden">
          <V21WindowStage
            key={`${activeV21Session.session_id}:${activeV21Window.window_id}`}
            sessionId={activeV21Session.session_id}
            windowView={activeV21Window}
            model={snap.model}
            mobile
            mobileHasAlert={mobileHasAlert}
            sidebarOpen={false}
            multiHost={multiHost}
            sessionMap={sessionMap}
            activityMap={activityMap}
            blockMetaMap={snap.model.blockMeta}
            undoBanner={snap.model.undoCloseBanner}
            reloadKeys={reloadKeys}
            onReload={bumpReload}
            onOpenMobileMenu={onOpenMobileMenu}
            onOpenSettings={onOpenSettings}
            onOpenShare={onOpenShare}
            renderFiles={renderFiles}
            renderBrowser={renderBrowser}
          />
        </div>
      )
    }

    const paneIds = activeWs ? collectPaneIds(activeWs.root).filter((id) => Boolean(activeWs.panes[id])) : []
    const activePaneId =
      activeWs && activeWs.panes[activeWs.focusedPaneId] ? activeWs.focusedPaneId : paneIds[0]
    const activeTab = activeWs && activePaneId ? activeWs.panes[activePaneId] : null

    return (
      <div
        className="bg-[var(--app-canvas)] absolute inset-0 flex flex-col overflow-hidden"
        style={paneIds.length > 1 ? ({ '--kb-safe-bottom': '0px' } as CSSProperties) : undefined}
      >
        {!hasActivePanes || !activeTab ? (
          <SplitPaneLanding mobile onOpenMobileMenu={onOpenMobileMenu} reserveLeftSpacer={false} />
        ) : (
          <>
            <div className="relative flex min-h-0 flex-1 overflow-hidden">
              <PaneLeaf
                tab={activeTab}
                focused
                visible={snap.mainView === 'workspace'}
                zoomed={false}
                otherZoomed={false}
                paneCount={1}
                mobile
                mobileHasAlert={mobileHasAlert}
                multiHost={multiHost}
                session={
                  activeTab.kind === 'terminal'
                    ? sessionMap.get(`${activeTab.node_ip}/${activeTab.name}`) ?? null
                    : null
                }
                activity={
                  activeTab.kind === 'terminal'
                    ? activityMap.get(`${activeTab.node_ip}/${activeTab.name}`)
                    : undefined
                }
                reloadKey={reloadKeys[activeTab.id] ?? 0}
                onReload={() => bumpReload(activeTab.id)}
                onOpenMobileMenu={onOpenMobileMenu}
                onOpenSettings={onOpenSettings}
                onOpenShare={onOpenShare}
                renderFiles={renderFiles}
                renderBrowser={renderBrowser}
              />
            </div>

            {paneIds.length > 1 && activeWs && (
              <div className="kore-mobile-glass border-border/70 safe-bottom flex min-h-[44px] shrink-0 items-center gap-1.5 overflow-x-auto border-t px-2 pt-1 [scrollbar-width:none] [&::-webkit-scrollbar]:hidden dark:border-white/[0.08]">
                {paneIds.map((pid, idx) => {
                  const paneTab = activeWs.panes[pid]
                  if (!paneTab) return null
                  const s = paneTab.kind === 'terminal' ? sessionMap.get(`${paneTab.node_ip}/${paneTab.name}`) : null
                  const label =
                    paneTab.kind === 'terminal'
                      ? s
                        ? humanSessionTitle(s, appStore.sessionTitle(s))
                        : paneTab.label || paneTab.name
                      : paneTab.kind === 'files'
                        ? basenameOf(paneTab.path)
                        : paneTab.kind === 'browser'
                          ? paneTab.url || t('flavor.browser')
                          : `${t('hierarchy.panel')} ${idx + 1}`
                  return (
                    <button
                      key={pid}
                      type="button"
                      onClick={() => appStore.focusPane(pid)}
                      className={cn(
                        'flex h-10 shrink-0 items-center rounded-lg px-3 text-xs transition-colors',
                        pid === activePaneId
                          ? 'bg-accent text-foreground font-medium'
                          : 'text-muted-foreground hover:text-foreground',
                      )}
                    >
                      {label}
                    </button>
                  )
                })}
              </div>
            )}
          </>
        )}
      </div>
    )
  }

  return (
    <div
      className={cn(
        'bg-[var(--app-canvas)] absolute inset-0 overflow-hidden p-2 pt-0',
        sidebarOpen && 'pl-0',
      )}
    >
      <div className="relative flex size-full flex-col">
        {!hasActivePanes && <SplitPaneLanding mobile={false} reserveLeftSpacer={!sidebarOpen} />}

        {useV21Stage && activeV21Session && activeV21Window ? (
          <V21WindowStage
            key={`${activeV21Session.session_id}:${activeV21Window.window_id}`}
            sessionId={activeV21Session.session_id}
            windowView={activeV21Window}
            model={snap.model}
            sidebarOpen={sidebarOpen}
            multiHost={multiHost}
            sessionMap={sessionMap}
            activityMap={activityMap}
            blockMetaMap={snap.model.blockMeta}
            undoBanner={snap.model.undoCloseBanner}
            reloadKeys={reloadKeys}
            onReload={bumpReload}
            onOpenShare={onOpenShare}
            renderFiles={renderFiles}
            renderBrowser={renderBrowser}
          />
        ) : (
          mountedWorkspaces.map((ws) => {
            const isActiveWs = ws.id === snap.activeWorkspaceId && snap.mainView === 'workspace'
            const paneCount = Object.keys(ws.panes).length
            const topLeftId = ws.zoomedPaneId || findTopLeftPaneId(ws.root)
            return (
              <div
                key={ws.id}
                aria-hidden={!isActiveWs}
                className={cn(
                  'absolute inset-0 flex min-h-0 min-w-0',
                  isActiveWs ? 'visible z-10' : 'pointer-events-none invisible z-0',
                )}
              >
                <SplitNodeView
                  node={ws.root}
                  ws={ws}
                  isActiveWs={isActiveWs}
                  paneCount={paneCount}
                  topLeftPaneId={topLeftId}
                  sidebarOpen={sidebarOpen}
                  inLowerSplit={false}
                  multiHost={multiHost}
                  sessionMap={sessionMap}
                  activityMap={activityMap}
                  reloadKeys={reloadKeys}
                  draggingId={draggingId}
                  onDraggingChange={setDraggingId}
                  onReload={bumpReload}
                  onOpenShare={onOpenShare}
                  renderFiles={renderFiles}
                  renderBrowser={renderBrowser}
                />
              </div>
            )
          })
        )}
      </div>
    </div>
  )
}

function SplitNodeView({
  node,
  ws,
  isActiveWs,
  paneCount,
  topLeftPaneId,
  sidebarOpen,
  inLowerSplit,
  multiHost,
  sessionMap,
  activityMap,
  reloadKeys,
  draggingId,
  onDraggingChange,
  onReload,
  onOpenShare,
  renderFiles,
  renderBrowser,
}: {
  node: UiSplitNode
  ws: Workspace
  isActiveWs: boolean
  paneCount: number
  topLeftPaneId: string
  sidebarOpen: boolean
  inLowerSplit: boolean
  multiHost: boolean
  sessionMap: Map<string, SessionBlock>
  activityMap: Map<string, ActivityRecord>
  reloadKeys: Record<string, number>
  draggingId: string | null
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
  const containerRef = useRef<HTMLDivElement>(null)
  const { t } = useI18n()

  if (node.type === 'pane') {
    const tab = ws.panes[node.paneId]
    if (!tab) return null
    const zoomed = ws.zoomedPaneId === tab.id
    const otherZoomed = Boolean(ws.zoomedPaneId && ws.zoomedPaneId !== tab.id)
    return (
      <PaneLeaf
        tab={tab}
        focused={isActiveWs && ws.focusedPaneId === tab.id}
        visible={isActiveWs && !otherZoomed}
        zoomed={zoomed}
        otherZoomed={otherZoomed}
        paneCount={paneCount}
        reserveLeftSpacer={!sidebarOpen && tab.id === topLeftPaneId}
        compactHeader={inLowerSplit && !zoomed}
        mobile={false}
        multiHost={multiHost}
        session={tab.kind === 'terminal' ? sessionMap.get(`${tab.node_ip}/${tab.name}`) ?? null : null}
        activity={tab.kind === 'terminal' ? activityMap.get(`${tab.node_ip}/${tab.name}`) : undefined}
        reloadKey={reloadKeys[tab.id] ?? 0}
        onReload={() => onReload(tab.id)}
        onOpenShare={onOpenShare}
        renderFiles={renderFiles}
        renderBrowser={renderBrowser}
      />
    )
  }

  const isRow = node.dir === 'row'
  const ratio = Math.max(0.15, Math.min(0.85, node.ratio || 0.5))

  const startDrag = (e: React.PointerEvent<HTMLDivElement>) => {
    if (e.button !== 0) return
    e.preventDefault()
    const rect = containerRef.current?.getBoundingClientRect()
    if (!rect) return
    onDraggingChange(node.id)
    const onMove = (ev: PointerEvent) => {
      const raw = isRow
        ? (ev.clientX - rect.left) / Math.max(1, rect.width)
        : (ev.clientY - rect.top) / Math.max(1, rect.height)
      appStore.setSplitRatio(node.id, Math.max(0.15, Math.min(0.85, raw)))
    }
    const onUp = () => {
      onDraggingChange(null)
      window.removeEventListener('pointermove', onMove)
      window.removeEventListener('pointerup', onUp)
    }
    window.addEventListener('pointermove', onMove)
    window.addEventListener('pointerup', onUp)
  }

  const shared = {
    ws, isActiveWs, paneCount, topLeftPaneId, sidebarOpen, multiHost,
    sessionMap, activityMap, reloadKeys, draggingId, onDraggingChange,
    onReload, onOpenShare, renderFiles, renderBrowser,
  }

  return (
    <div ref={containerRef} className={cn('flex min-h-0 min-w-0 flex-1', isRow ? 'flex-row' : 'flex-col')}>
      <div style={{ flexBasis: `${ratio * 100}%` }} className="flex min-h-0 min-w-0 shrink-0 grow-0">
        <SplitNodeView node={node.a} inLowerSplit={inLowerSplit} {...shared} />
      </div>
      <div
        role="separator"
        aria-orientation={isRow ? 'vertical' : 'horizontal'}
        aria-label={t('stage.resizeSplit')}
        data-on={draggingId === node.id ? '1' : undefined}
        title={t('stage.resizeSplitHint')}
        onPointerDown={startDrag}
        onDoubleClick={() => appStore.setSplitRatio(node.id, 0.5)}
        className={cn(
          'pane-divider relative shrink-0 touch-none select-none',
          isRow ? 'is-vertical' : 'is-horizontal',
        )}
      >
        <span className="pane-divider__pill" aria-hidden="true" />
      </div>
      <div style={{ flexBasis: `${(1 - ratio) * 100}%` }} className="flex min-h-0 min-w-0 flex-1">
        <SplitNodeView node={node.b} inLowerSplit={inLowerSplit || !isRow} {...shared} />
      </div>
    </div>
  )
}
