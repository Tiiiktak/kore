import { useMemo, useRef, useState } from 'react'
import {
  ChevronDown,
  ChevronRight,
  FolderOpen,
  Pin,
  Plus,
  Search,
  Server,
  Settings,
  X,
} from 'lucide-react'
import { toast } from 'sonner'
import { killBlock } from '@/core/api'
import { appStore, useAppStore } from '@/core/store'
import type { ActivityRecord, SessionBlock } from '@/core/types'
import { NewTerminalPopover } from '@/components/shell/NewTerminalPopover'
import { SidebarSessionRow } from '@/components/shell/SidebarSessionRow'
import { buildSidebarGroups, humanSessionTitle, sessionProvider } from '@/components/shell/helpers'

export function Sidebar({
  mobile,
  onOpenHosts,
  onOpenSettings,
  onOpenShare,
}: {
  mobile: boolean
  onOpenHosts: () => void
  onOpenSettings: () => void
  onOpenShare: (s: SessionBlock) => void
}) {
  const snap = useAppStore()
  const [newOpen, setNewOpen] = useState(false)
  const [collapsed, setCollapsed] = useState<Record<string, boolean>>({})
  const [confirmKill, setConfirmKill] = useState<string | null>(null)
  const [killingKey, setKillingKey] = useState<string | null>(null)
  const [resizing, setResizing] = useState(false)
  const dragRef = useRef<{ x: number; width: number } | null>(null)

  const nodes = snap.roster?.nodes ?? []
  const unreachable = useMemo(
    () => new Set(snap.roster?.unreachable_nodes ?? []),
    [snap.roster?.unreachable_nodes],
  )
  const multiHost = nodes.length > 1

  const activityMap = useMemo(() => {
    const map = new Map<string, ActivityRecord>()
    for (const act of snap.activities) {
      const k = act.session_key || `${act.node_ip}/${act.name}`
      const prev = map.get(k)
      if (!prev || act.updated_at > prev.updated_at) map.set(k, act)
    }
    return map
  }, [snap.activities])

  const activeWs = snap.workspaces.find((w) => w.id === snap.activeWorkspaceId)
  const focusedTab = activeWs ? activeWs.panes[activeWs.focusedPaneId] : undefined
  const activeTermKey =
    snap.mainView === 'workspace' && focusedTab?.kind === 'terminal'
      ? `${focusedTab.node_ip}/${focusedTab.name}`
      : null

  const filteredSessions = useMemo(() => {
    const q = snap.searchQuery.trim().toLowerCase()
    return (snap.roster?.sessions ?? []).filter((s) => {
      if (snap.nodeFilter && s.node_ip !== snap.nodeFilter) return false
      if (!q) return true
      const hay = [
        humanSessionTitle(s, appStore.sessionTitle(s)),
        s.live_cwd || s.cwd,
        appStore.nodeLabel(s.node_ip),
        sessionProvider(s) || '',
        s.summary || '',
      ]
        .join(' ')
        .toLowerCase()
      return hay.includes(q)
    })
  }, [snap.roster?.sessions, snap.nodeFilter, snap.searchQuery])

  const groups = useMemo(
    () =>
      buildSidebarGroups({
        groupBy: snap.prefs.sidebarGroupBy,
        sessions: filteredSessions,
        nodes,
        savedProjects: snap.savedProjects,
        unreachable,
        nodeFilter: snap.nodeFilter,
        query: snap.searchQuery,
        nodeLabel: (ip) => appStore.nodeLabel(ip),
      }),
    [snap.prefs.sidebarGroupBy, filteredSessions, nodes, snap.savedProjects, unreachable, snap.nodeFilter, snap.searchQuery],
  )

  if (!mobile && snap.sidebarCollapsed) return null

  const onlineCount = nodes.filter((n) => !unreachable.has(n.node_ip)).length
  const totalCount = nodes.length

  const startResize = (e: React.PointerEvent<HTMLDivElement>) => {
    e.preventDefault()
    dragRef.current = { x: e.clientX, width: snap.sidebarWidth }
    setResizing(true)
    const onMove = (ev: PointerEvent) => {
      if (!dragRef.current) return
      appStore.setSidebarWidth(Math.max(220, Math.min(440, dragRef.current.width + (ev.clientX - dragRef.current.x))))
    }
    const onUp = () => {
      setResizing(false)
      dragRef.current = null
      window.removeEventListener('pointermove', onMove)
      window.removeEventListener('pointerup', onUp)
    }
    window.addEventListener('pointermove', onMove)
    window.addEventListener('pointerup', onUp)
  }

  const openSession = (s: SessionBlock, split?: 'right' | 'down') => {
    appStore.openSession(s, split ? { split } : undefined)
    appStore.markSeen(`${s.node_ip}/${s.name}`)
    if (mobile) appStore.setMobileTab('stage')
  }

  const handleKill = async (s: SessionBlock) => {
    const key = `${s.node_ip}/${s.name}`
    setKillingKey(key)
    try {
      const res = await killBlock(s.node_ip, s.name)
      if (res.ok) {
        toast.success(`已关闭 ${humanSessionTitle(s, appStore.sessionTitle(s))}`)
        void appStore.refreshRoster()
      } else {
        toast.error('关闭终端失败')
      }
    } catch {
      toast.error('关闭终端失败')
    } finally {
      setKillingKey(null)
      setConfirmKill(null)
    }
  }

  return (
    <aside
      style={mobile ? undefined : { width: snap.sidebarWidth }}
      className={`relative flex shrink-0 flex-col bg-[var(--bg-rail)] text-[var(--text)] select-none ${
        mobile ? 'h-full w-full' : 'h-full border-r border-[var(--border)]'
      }`}
    >
      {/* Top search + Coral [+] */}
      <div className="flex items-center gap-1.5 border-b border-[var(--border)] p-2">
        <div className="relative flex flex-1 items-center">
          <Search className="pointer-events-none absolute left-2 size-3.5 text-[var(--text-muted)]" />
          <input
            type="text"
            value={snap.searchQuery}
            onChange={(e) => appStore.setSearchQuery(e.target.value)}
            placeholder="筛选会话、项目、机器…"
            className="h-7 w-full rounded-md border border-[var(--border)] bg-[var(--bg-canvas)] pr-6 pl-7 text-[12px] text-[var(--text)] placeholder:text-[var(--text-muted)]/70 outline-none focus:border-[var(--brand)]"
          />
          {snap.searchQuery && (
            <button
              type="button"
              onClick={() => appStore.setSearchQuery('')}
              className="absolute right-1.5 rounded p-0.5 text-[var(--text-muted)] hover:text-[var(--text)]"
            >
              <X className="size-3" />
            </button>
          )}
        </div>
        <button
          type="button"
          onClick={() => setNewOpen((v) => !v)}
          title="新建终端"
          className="flex h-7 w-7 shrink-0 items-center justify-center rounded-md bg-[var(--brand)] text-white shadow-xs transition hover:brightness-110 active:scale-95"
        >
          <Plus className="size-4" />
        </button>
      </div>

      <NewTerminalPopover open={newOpen} onClose={() => setNewOpen(false)} mobile={mobile} />

      {/* Grouping segmented pill + multi-host filter pills */}
      <div className="space-y-1.5 border-b border-[var(--border)] px-2 py-1.5">
        <div className="grid grid-cols-2 rounded-md border border-[var(--border)] bg-[var(--bg-canvas)]/80 p-0.5 text-[11px] font-medium">
          {(['project', 'node'] as const).map((mode) => (
            <button
              key={mode}
              type="button"
              onClick={() => appStore.setPrefs({ sidebarGroupBy: mode })}
              className={`rounded py-1 transition-colors ${
                snap.prefs.sidebarGroupBy === mode
                  ? 'bg-[var(--bg-elevated)] text-[var(--text)] shadow-xs'
                  : 'text-[var(--text-muted)] hover:text-[var(--text)]'
              }`}
            >
              {mode === 'project' ? '按项目' : '按机器'}
            </button>
          ))}
        </div>

        {multiHost && (
          <div className="flex gap-1 overflow-x-auto pb-0.5">
            <button
              type="button"
              onClick={() => appStore.setNodeFilter(null)}
              className={`shrink-0 rounded-full px-2 py-0.5 text-[10.5px] font-medium ${
                snap.nodeFilter === null
                  ? 'bg-[var(--brand)]/18 text-[var(--brand)]'
                  : 'bg-[var(--bg-canvas)] text-[var(--text-muted)] hover:text-[var(--text)]'
              }`}
            >
              全部
            </button>
            {nodes.map((n) => {
              const active = snap.nodeFilter === n.node_ip
              return (
                <button
                  key={n.node_ip}
                  type="button"
                  onClick={() => appStore.setNodeFilter(active ? null : n.node_ip)}
                  className={`inline-flex shrink-0 items-center gap-1 rounded-full px-2 py-0.5 text-[10.5px] font-medium ${
                    active
                      ? 'bg-[var(--brand)]/18 text-[var(--brand)]'
                      : 'bg-[var(--bg-canvas)] text-[var(--text-muted)] hover:text-[var(--text)]'
                  }`}
                >
                  <span className={`size-1.5 rounded-full ${unreachable.has(n.node_ip) ? 'bg-[var(--bad)]' : 'bg-[var(--ok)]'}`} />
                  <span className="max-w-[90px] truncate">{appStore.nodeLabel(n.node_ip)}</span>
                </button>
              )
            })}
          </div>
        )}
      </div>

      {/* Session tree */}
      <div className="flex-1 overflow-y-auto px-1.5 py-2">
        {groups.length === 0 ? (
          <div className="flex flex-col items-center justify-center gap-2 px-4 py-10 text-center">
            <p className="text-[12px] text-[var(--text-muted)]">
              {snap.searchQuery ? '没有匹配的会话' : '暂无活跃终端会话'}
            </p>
            <button
              type="button"
              onClick={() => setNewOpen(true)}
              className="inline-flex items-center gap-1 rounded-md bg-[var(--brand)]/15 px-2.5 py-1 text-[11.5px] font-medium text-[var(--brand)] hover:bg-[var(--brand)]/25"
            >
              <Plus className="size-3.5" />
              <span>新建终端</span>
            </button>
          </div>
        ) : (
          <div className="space-y-2.5">
            {groups.map((g) => {
              const isCollapsed = Boolean(collapsed[g.key])
              return (
                <section key={g.key}>
                  <div className="group/hdr flex items-center gap-1 rounded-md px-1.5 py-1 text-[11px] font-medium text-[var(--text-muted)] hover:bg-[var(--bg-hover)]/70">
                    <button
                      type="button"
                      onClick={() => setCollapsed((m) => ({ ...m, [g.key]: !m[g.key] }))}
                      className="flex min-w-0 flex-1 items-center gap-1 text-left"
                    >
                      {isCollapsed ? <ChevronRight className="size-3 shrink-0 opacity-70" /> : <ChevronDown className="size-3 shrink-0 opacity-70" />}
                      {snap.prefs.sidebarGroupBy === 'node' && (
                        <span className={`size-1.5 shrink-0 rounded-full ${g.offline ? 'bg-[var(--bad)]' : 'bg-[var(--ok)]'}`} />
                      )}
                      <span className="truncate font-semibold text-[var(--text)]/90">{g.label}</span>
                      {g.sublabel && (
                        <span className="hidden truncate font-mono text-[10px] text-[var(--text-muted)]/70 sm:inline">
                          {g.sublabel}
                        </span>
                      )}
                      <span className="ml-0.5 rounded bg-[var(--bg-canvas)] px-1 font-mono text-[9.5px] text-[var(--text-muted)]">
                        {g.sessions.length}
                      </span>
                    </button>

                    <div className="flex shrink-0 items-center gap-0.5 opacity-80 group-hover/hdr:opacity-100">
                      {snap.prefs.sidebarGroupBy === 'project' && (
                        <button
                          type="button"
                          onClick={() => appStore.togglePinProject(g.nodeIp, g.cwd)}
                          title={g.pinned ? '取消置顶' : '置顶项目'}
                          className={`rounded p-1 hover:bg-[var(--bg-elevated)] ${g.pinned ? 'text-[var(--brand)]' : 'text-[var(--text-muted)] hover:text-[var(--text)]'}`}
                        >
                          <Pin className="size-3" />
                        </button>
                      )}
                      <button
                        type="button"
                        onClick={() => {
                          appStore.openFiles(g.nodeIp, g.cwd)
                          if (mobile) appStore.setMobileTab('stage')
                        }}
                        title="浏览目录文件"
                        className="rounded p-1 text-[var(--text-muted)] hover:bg-[var(--bg-elevated)] hover:text-[var(--text)]"
                      >
                        <FolderOpen className="size-3" />
                      </button>
                      <button
                        type="button"
                        onClick={async () => {
                          const ok = await appStore.launchTerminal({ node_ip: g.nodeIp, cwd: g.cwd })
                          if (ok && mobile) appStore.setMobileTab('stage')
                          if (!ok) toast.error('创建终端失败')
                        }}
                        title="在此新建终端"
                        className="rounded p-1 text-[var(--text-muted)] hover:bg-[var(--bg-elevated)] hover:text-[var(--brand)]"
                      >
                        <Plus className="size-3.5" />
                      </button>
                    </div>
                  </div>

                  {!isCollapsed && (
                    <div className="mt-0.5 space-y-0.5 pl-1">
                      {g.sessions.map((s) => {
                        const sKey = `${s.node_ip}/${s.name}`
                        const isActive = activeTermKey === sKey
                        const act = activityMap.get(sKey)
                        const seenAt = snap.seenSeqs[sKey] ?? 0
                        const isUnread =
                          !isActive &&
                          (s.state === 'waiting' ||
                            Boolean(act && act.updated_at > seenAt && (act.state === 'blocked' || act.state === 'done' || act.state === 'error')))
                        return (
                          <SidebarSessionRow
                            key={sKey}
                            session={s}
                            storeTitle={appStore.sessionTitle(s)}
                            activity={act}
                            isActive={isActive}
                            isUnread={isUnread}
                            mobile={mobile}
                            confirming={confirmKill === sKey}
                            killing={killingKey === sKey}
                            onOpen={() => openSession(s)}
                            onSplitRight={() => openSession(s, 'right')}
                            onShare={() => onOpenShare(s)}
                            onAskKill={() => setConfirmKill(sKey)}
                            onConfirmKill={() => void handleKill(s)}
                            onCancelKill={() => setConfirmKill(null)}
                          />
                        )
                      })}
                    </div>
                  )}
                </section>
              )
            })}
          </div>
        )}
      </div>

      {/* Bottom status footer */}
      <div className="flex h-9 shrink-0 items-center justify-between border-t border-[var(--border)] px-2.5 text-[11px] text-[var(--text-muted)]">
        <button
          type="button"
          onClick={onOpenHosts}
          className="flex min-w-0 items-center gap-1.5 rounded-md px-1.5 py-1 transition-colors hover:bg-[var(--bg-hover)] hover:text-[var(--text)]"
        >
          <span
            className={`size-2 shrink-0 rounded-full ${
              totalCount > 0 && onlineCount === totalCount
                ? 'bg-[var(--ok)]'
                : onlineCount > 0
                  ? 'bg-[var(--warn)]'
                  : 'bg-[var(--bad)]'
            }`}
          />
          <Server className="size-3 shrink-0 opacity-75" />
          <span className="truncate font-medium">
            {onlineCount}/{totalCount} 机器在线
          </span>
        </button>
        <button
          type="button"
          onClick={onOpenSettings}
          title="应用设置"
          className="rounded-md p-1.5 text-[var(--text-muted)] hover:bg-[var(--bg-hover)] hover:text-[var(--text)]"
        >
          <Settings className="size-3.5" />
        </button>
      </div>

      {!mobile && (
        <div
          onPointerDown={startResize}
          title="拖拽调整侧边栏宽度"
          className={`absolute top-0 -right-0.5 bottom-0 z-20 w-1.5 cursor-col-resize transition-colors hover:bg-[var(--brand)]/60 ${
            resizing ? 'bg-[var(--brand)]' : 'bg-transparent'
          }`}
        />
      )}
    </aside>
  )
}
