import { useEffect, useMemo, useRef, useState } from 'react'
import { Plus } from 'lucide-react'
import { appStore, useAppStore } from '@/core/store'
import type { PaneTab, SessionBlock, UiSplitNode, Workspace } from '@/core/types'
import { BrandMark } from '@/components/icons/BrandMark'
import { PaneLeaf } from '@/components/stage/PaneLeaf'

const MAX_MOUNTED_WORKSPACES = 6

export function SplitStage({
  mobile,
  onOpenShare,
  renderFiles,
  renderBrowser,
}: {
  mobile: boolean
  onOpenShare: (s: SessionBlock) => void
  renderFiles: (tab: Extract<PaneTab, { kind: 'files' }>) => React.ReactNode
  renderBrowser: (tab: Extract<PaneTab, { kind: 'browser' }>) => React.ReactNode
}) {
  const snap = useAppStore()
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

  const nodes = snap.roster?.nodes ?? []
  const multiHost = nodes.length > 1
  const unreachable = useMemo(
    () => new Set(snap.roster?.unreachable_nodes ?? []),
    [snap.roster?.unreachable_nodes],
  )

  const activeWs = snap.workspaces.find((w) => w.id === snap.activeWorkspaceId)
  const hasActivePanes = Boolean(activeWs && Object.keys(activeWs.panes).length > 0)

  const mountedWorkspaces = useMemo(() => {
    const byId = new Map(snap.workspaces.map((w) => [w.id, w]))
    return mountedIds
      .map((id) => byId.get(id))
      .filter((w): w is Workspace => Boolean(w && Object.keys(w.panes).length > 0))
  }, [mountedIds, snap.workspaces])

  const bumpReload = (paneId: string) =>
    setReloadKeys((m) => ({ ...m, [paneId]: (m[paneId] ?? 0) + 1 }))

  return (
    <main className="relative flex min-h-0 min-w-0 flex-1 overflow-hidden bg-[var(--bg-canvas)]">
      {!hasActivePanes && (
        <div className="relative z-10 flex flex-1 items-center justify-center p-6">
          <div className="w-full max-w-[440px] rounded-2xl border border-[var(--border)] bg-[var(--bg-elevated)]/90 p-6 text-center shadow-xl">
            <div className="mx-auto mb-3 flex size-12 items-center justify-center rounded-2xl border border-[var(--border)] bg-[var(--bg-canvas)]">
              <BrandMark animate="hover" className="size-6" />
            </div>
            <h1 className="text-[16px] font-semibold tracking-tight text-[var(--text)]">Kore Workbench</h1>
            <p className="mt-1 text-[12px] text-[var(--text-muted)]">
              多主机实时终端与 Agent 工作台 · 0ms 切换、原生分屏
            </p>

            <div className="mt-5 flex justify-center">
              <button
                type="button"
                onClick={() =>
                  void appStore.launchTerminal({
                    node_ip: snap.prefs.defaultNodeIp || undefined,
                    cwd: snap.prefs.defaultCwd || '~',
                  })
                }
                className="inline-flex items-center gap-1.5 rounded-lg bg-[var(--brand)] px-4 py-2 text-[12.5px] font-medium text-white shadow-sm transition hover:brightness-110 active:scale-95"
              >
                <Plus className="size-4" />
                <span>新建终端</span>
              </button>
            </div>

            {nodes.length > 0 && (
              <div className="mt-5 border-t border-[var(--border)] pt-4">
                <div className="mb-2 text-[11px] font-medium text-[var(--text-muted)]">在指定机器快速启动</div>
                <div className="flex flex-wrap justify-center gap-1.5">
                  {nodes.map((n) => (
                    <button
                      key={n.node_ip}
                      type="button"
                      onClick={() =>
                        void appStore.launchTerminal({
                          node_ip: n.node_ip,
                          cwd: snap.prefs.defaultCwd || '~',
                        })
                      }
                      className="inline-flex items-center gap-1.5 rounded-full border border-[var(--border)] bg-[var(--bg-canvas)] px-2.5 py-1 text-[11px] font-medium text-[var(--text)] transition-colors hover:border-[var(--brand)]/60 hover:bg-[var(--bg-hover)]"
                    >
                      <span className={`size-1.5 rounded-full ${unreachable.has(n.node_ip) ? 'bg-[var(--bad)]' : 'bg-[var(--ok)]'}`} />
                      <span>{appStore.nodeLabel(n.node_ip)}</span>
                    </button>
                  ))}
                </div>
              </div>
            )}

            {!mobile && (
              <div className="mt-5 flex items-center justify-center gap-3 text-[10.5px] text-[var(--text-muted)]">
                <span><kbd className="rounded border border-[var(--border)] bg-[var(--bg-canvas)] px-1 py-0.5 font-mono">⌘K</kbd> 命令面板</span>
                <span><kbd className="rounded border border-[var(--border)] bg-[var(--bg-canvas)] px-1 py-0.5 font-mono">⌘\</kbd> 分屏</span>
                <span><kbd className="rounded border border-[var(--border)] bg-[var(--bg-canvas)] px-1 py-0.5 font-mono">⌘B</kbd> 侧边栏</span>
              </div>
            )}
          </div>
        </div>
      )}

      {mountedWorkspaces.map((ws) => {
        const isActiveWs = ws.id === snap.activeWorkspaceId && snap.mainView === 'workspace'
        return (
          <div
            key={ws.id}
            aria-hidden={!isActiveWs}
            className={`absolute inset-0 flex min-h-0 min-w-0 ${
              isActiveWs ? 'visible z-10 opacity-100' : 'pointer-events-none invisible z-0 opacity-0'
            }`}
          >
            <SplitNodeView
              node={ws.root}
              ws={ws}
              isActiveWs={isActiveWs}
              mobile={mobile}
              multiHost={multiHost}
              sessionMap={sessionMap}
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
      })}
    </main>
  )
}

function SplitNodeView({
  node,
  ws,
  isActiveWs,
  mobile,
  multiHost,
  sessionMap,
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
  mobile: boolean
  multiHost: boolean
  sessionMap: Map<string, SessionBlock>
  reloadKeys: Record<string, number>
  draggingId: string | null
  onDraggingChange: (id: string | null) => void
  onReload: (paneId: string) => void
  onOpenShare: (s: SessionBlock) => void
  renderFiles: (tab: Extract<PaneTab, { kind: 'files' }>) => React.ReactNode
  renderBrowser: (tab: Extract<PaneTab, { kind: 'browser' }>) => React.ReactNode
}) {
  const containerRef = useRef<HTMLDivElement>(null)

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
        mobile={mobile}
        multiHost={multiHost}
        session={tab.kind === 'terminal' ? sessionMap.get(`${tab.node_ip}/${tab.name}`) ?? null : null}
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

  return (
    <div ref={containerRef} className={`flex min-h-0 min-w-0 flex-1 ${isRow ? 'flex-row' : 'flex-col'}`}>
      <div style={{ flexBasis: `${ratio * 100}%` }} className="flex min-h-0 min-w-0 shrink-0 grow-0">
        <SplitNodeView
          node={node.a}
          ws={ws}
          isActiveWs={isActiveWs}
          mobile={mobile}
          multiHost={multiHost}
          sessionMap={sessionMap}
          reloadKeys={reloadKeys}
          draggingId={draggingId}
          onDraggingChange={onDraggingChange}
          onReload={onReload}
          onOpenShare={onOpenShare}
          renderFiles={renderFiles}
          renderBrowser={renderBrowser}
        />
      </div>
      <div
        role="separator"
        aria-orientation={isRow ? 'vertical' : 'horizontal'}
        title="拖拽调整分屏比例 · 双击重置 50/50"
        onPointerDown={startDrag}
        onDoubleClick={() => appStore.setSplitRatio(node.id, 0.5)}
        className={`shrink-0 transition-colors ${isRow ? 'w-[3px] cursor-col-resize' : 'h-[3px] cursor-row-resize'} ${
          draggingId === node.id ? 'bg-[var(--brand)]' : 'bg-[var(--border)] hover:bg-[var(--brand)]/75'
        }`}
      />
      <div style={{ flexBasis: `${(1 - ratio) * 100}%` }} className="flex min-h-0 min-w-0 flex-1">
        <SplitNodeView
          node={node.b}
          ws={ws}
          isActiveWs={isActiveWs}
          mobile={mobile}
          multiHost={multiHost}
          sessionMap={sessionMap}
          reloadKeys={reloadKeys}
          draggingId={draggingId}
          onDraggingChange={onDraggingChange}
          onReload={onReload}
          onOpenShare={onOpenShare}
          renderFiles={renderFiles}
          renderBrowser={renderBrowser}
        />
      </div>
    </div>
  )
}
