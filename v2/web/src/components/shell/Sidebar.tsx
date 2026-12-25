import { useMemo, useRef, useState } from 'react'
import {
  Folder,
  LayoutGrid,
  PanelLeftClose,
  Plus,
  RefreshCw,
  Search,
  Server,
  Settings,
  X,
} from 'lucide-react'
import { toast } from 'sonner'
import { killBlock } from '@/core/api'
import { appStore, useAppStore } from '@/core/store'
import { useI18n } from '@/core/useI18n'
import type { ActivityRecord, SessionBlock } from '@/core/types'
import { cn } from '@/core/utils'
import { BrandMark } from '@/components/icons/BrandMark'
import { NewTerminalPopover } from '@/components/shell/NewTerminalPopover'
import { ServerProfileMenu } from '@/components/shell/ServerProfileMenu'
import { SidebarActivityList } from '@/components/shell/SidebarActivityList'
import { SidebarFilterControls } from '@/components/shell/SidebarFilterControls'
import { SidebarGroupList } from '@/components/shell/SidebarGroupList'
import { SidebarSessionTree } from '@/components/shell/SidebarSessionTree'
import {
  buildSidebarGroups,
  humanSessionTitle,
  sessionProvider,
  wsHealthMeta,
} from '@/components/shell/helpers'

const MIN_W = 228
const MAX_W = 420
const DEFAULT_W = 264

export function Sidebar({
  mobile,
  mobileHome = false,
  onAfterSelect,
  onOpenOverview,
  onOpenPalette,
  onOpenHosts,
  onOpenSettings,
  onOpenShare,
}: {
  mobile: boolean
  mobileHome?: boolean
  onAfterSelect?: () => void
  onOpenOverview?: () => void
  onOpenPalette: () => void
  onOpenHosts: () => void
  onOpenSettings: () => void
  onOpenShare: (s: SessionBlock) => void
}) {
  const snap = useAppStore()
  const { t, lang } = useI18n()
  const [newOpen, setNewOpen] = useState(false)
  const [refreshing, setRefreshing] = useState(false)
  const [collapsed, setCollapsed] = useState<Record<string, boolean>>({})
  const [confirmKill, setConfirmKill] = useState<string | null>(null)
  const [killingKey, setKillingKey] = useState<string | null>(null)
  const [resizing, setResizing] = useState(false)
  const dragRef = useRef<{ x: number; width: number } | null>(null)

  const nodes = snap.roster?.nodes ?? []
  const allSessions = useMemo(
    () =>
      (snap.roster?.sessions ?? []).filter(
        (s) => s.dormant || (s.state !== 'exited' && String(s.state) !== 'dead'),
      ),
    [snap.roster?.sessions],
  )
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

  const activityBadge = useMemo(() => {
    let count = 0
    for (const meta of Object.values(snap.model.blockMeta)) {
      if (meta.activityState === 'blocked' || meta.activityState === 'error' || meta.unread) count++
    }
    return count
  }, [snap.model.blockMeta])

  const needsYou = useMemo(
    () =>
      allSessions.some((s) => s.state === 'waiting') ||
      snap.activities.some((a) => a.state === 'blocked' || a.state === 'error') ||
      Object.values(snap.model.blockMeta).some(
        (m) => m.activityState === 'blocked' || m.activityState === 'error',
      ),
    [allSessions, snap.activities, snap.model.blockMeta],
  )
  const doneSomewhere = useMemo(
    () =>
      allSessions.some((s) => s.state === 'done') ||
      Object.values(snap.model.blockMeta).some((m) => m.activityState === 'done'),
    [allSessions, snap.model.blockMeta],
  )

  const filteredSessions = useMemo(() => {
    const q = snap.searchQuery.trim().toLowerCase()
    return allSessions.filter((s) => {
      if (snap.nodeFilter && s.node_ip !== snap.nodeFilter) return false
      if (!q) return true
      return [
        humanSessionTitle(s, appStore.sessionTitle(s)),
        s.live_cwd || s.cwd,
        appStore.nodeLabel(s.node_ip),
        sessionProvider(s) || '',
        s.summary || '',
      ]
        .join(' ')
        .toLowerCase()
        .includes(q)
    })
  }, [allSessions, snap.nodeFilter, snap.searchQuery])

  const legacyGroupBy: 'project' | 'node' = snap.prefs.sidebarGroupBy === 'node' ? 'node' : 'project'
  const groups = useMemo(
    () =>
      buildSidebarGroups({
        groupBy: legacyGroupBy,
        sessions: filteredSessions,
        nodes,
        savedProjects: snap.savedProjects,
        unreachable,
        nodeFilter: snap.nodeFilter,
        query: snap.searchQuery,
        nodeLabel: (ip) => appStore.nodeLabel(ip),
      }),
    [legacyGroupBy, filteredSessions, nodes, snap.savedProjects, unreachable, snap.nodeFilter, snap.searchQuery],
  )

  if (!mobile && snap.sidebarCollapsed) return null

  const health = wsHealthMeta(
    snap.wsState,
    snap.rttMs,
    snap.model.serverStatus?.version || snap.roster?.version,
    lang,
  )
  const widthPx = Math.max(MIN_W, Math.min(MAX_W, snap.sidebarWidth || DEFAULT_W))
  const defaultNodeIp = nodes.find((n) => n.self)?.node_ip || nodes[0]?.node_ip || ''

  const startResize = (e: React.PointerEvent<HTMLDivElement>) => {
    e.preventDefault()
    dragRef.current = { x: e.clientX, width: widthPx }
    setResizing(true)
    const onMove = (ev: PointerEvent) => {
      if (!dragRef.current) return
      appStore.setSidebarWidth(Math.max(MIN_W, Math.min(MAX_W, dragRef.current.width + (ev.clientX - dragRef.current.x))))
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
    onAfterSelect?.()
  }

  const handleRefresh = async () => {
    setRefreshing(true)
    try { await appStore.refreshRoster() } finally { setRefreshing(false) }
  }

  const handleKill = async (s: SessionBlock) => {
    const key = `${s.node_ip}/${s.name}`
    setKillingKey(key)
    try {
      const res = await killBlock(s.node_ip, s.name)
      if (res.ok) {
        toast.success(t('sidebar.closedSessionToast', { title: humanSessionTitle(s, appStore.sessionTitle(s)) }))
        void appStore.refreshRoster()
      } else toast.error(t('sidebar.closeTerminalFailed'))
    } catch {
      toast.error(t('sidebar.closeTerminalFailed'))
    } finally {
      setKillingKey(null)
      setConfirmKill(null)
    }
  }

  return (
    <aside
      aria-label={t('sidebar.ariaLabel')}
      style={mobile ? undefined : { width: widthPx }}
      className={cn(
        'relative flex shrink-0 flex-col select-none',
        mobileHome
          ? 'bg-[var(--app-canvas)] h-full w-full'
          : mobile
            ? 'bg-[var(--worktree-sidebar)] border-[var(--worktree-sidebar-border)] h-full w-full border-r'
            : 'bg-[var(--worktree-sidebar)] h-full',
      )}
    >
      {mobileHome ? (
        <header className="safe-top border-border/40 bg-[var(--app-canvas)] flex min-h-[52px] shrink-0 items-center gap-2 border-b px-3.5">
          <BrandMark animate="hover" className="size-5 shrink-0 text-[var(--claude)]" />
          <div
            role="group"
            aria-label={t('sidebar.switchHomeView')}
            className="inline-flex h-[30px] items-center rounded-full bg-foreground/[0.055] p-[2px] text-[12px] ring-1 ring-foreground/[0.06] dark:bg-white/[0.055] dark:ring-white/[0.07]"
          >
            <button
              type="button"
              aria-pressed
              className="inline-flex h-[26px] items-center gap-1 rounded-full bg-background px-2.5 font-medium text-foreground shadow-[0_1px_2px_rgba(0,0,0,0.12)] dark:bg-white/[0.13] dark:text-zinc-50 dark:shadow-[0_1px_3px_rgba(0,0,0,0.35)]"
            >
              <Folder className="size-3.5" />
              <span>{t('hierarchy.session')}</span>
            </button>
            <button
              type="button"
              onClick={() => onOpenOverview?.()}
              className="text-muted-foreground/80 hover:text-foreground inline-flex h-[26px] items-center gap-1.5 rounded-full px-2.5 transition-colors"
            >
              <LayoutGrid className="size-3.5" />
              <span>{t('app.overview')}</span>
              {(needsYou || doneSomewhere) && (
                <span
                  className={cn('size-1.5 shrink-0 rounded-full', needsYou && 'kore-blink')}
                  style={{ background: needsYou ? 'var(--st-waiting)' : 'var(--st-done)' }}
                  aria-hidden
                />
              )}
            </button>
          </div>

          <div className="ml-auto flex items-center gap-0.5">
            <button
              type="button"
              onClick={() => void handleRefresh()}
              disabled={refreshing}
              aria-label={t('app.refresh')}
              className="text-muted-foreground hover:bg-accent hover:text-foreground flex size-9 items-center justify-center rounded-xl transition-colors disabled:opacity-50"
            >
              <RefreshCw className={cn('size-[18px]', refreshing && 'animate-spin')} strokeWidth={1.85} />
            </button>
            <button
              type="button"
              onClick={() => setNewOpen((v) => !v)}
              aria-label={t('sidebar.newTrigger')}
              className="text-muted-foreground hover:bg-accent hover:text-foreground flex size-9 items-center justify-center rounded-xl transition-colors"
            >
              <Plus className="size-[18px]" strokeWidth={1.85} />
            </button>
          </div>
        </header>
      ) : (
        <div
          className={cn(
            'flex shrink-0 items-center justify-between px-3',
            mobile
              ? 'safe-top min-h-[calc(var(--chrome-header-h)+env(safe-area-inset-top,0px))]'
              : 'h-[var(--chrome-header-h)]',
          )}
        >
          <ServerProfileMenu />
          {!mobile && (
            <button
              type="button"
              onClick={() => appStore.toggleSidebar()}
              title={t('app.collapseSidebar')}
              aria-label={t('app.collapseSidebar')}
              className="text-muted-foreground hover:bg-[var(--worktree-sidebar-accent)] hover:text-foreground flex size-7 items-center justify-center rounded-lg transition-colors"
            >
              <PanelLeftClose className="size-4" />
            </button>
          )}
        </div>
      )}

      <div className={cn('flex shrink-0 flex-col pb-2', mobileHome ? 'gap-2 px-3.5 pt-2.5' : 'gap-1.5 px-2 pt-1')}>
        <div className="flex items-center gap-1.5">
          <div
            className={cn(
              'bg-foreground/[0.04] hover:bg-foreground/[0.06] focus-within:bg-foreground/[0.065] focus-within:border-border/80 relative flex min-w-0 flex-1 items-center gap-1.5 rounded-full border border-transparent transition-colors',
              mobileHome ? 'h-9 px-3' : 'h-8 px-2.5',
            )}
          >
            <Search className="text-muted-foreground/60 size-3.5 shrink-0" />
            <input
              value={snap.searchQuery}
              onChange={(e) => appStore.setSearchQuery(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === 'Escape' && snap.searchQuery) {
                  e.preventDefault()
                  e.stopPropagation()
                  appStore.setSearchQuery('')
                }
              }}
              placeholder={t('sidebar.searchPlaceholder')}
              aria-label={t('sidebar.searchAria')}
              className="text-foreground placeholder:text-muted-foreground/60 min-w-0 flex-1 bg-transparent text-[16px] sm:text-[12.5px] outline-none"
            />
            {snap.searchQuery ? (
              <button
                type="button"
                onClick={() => appStore.setSearchQuery('')}
                aria-label={t('sidebar.clearSearch')}
                className="text-muted-foreground hover:text-foreground flex size-4 shrink-0 items-center justify-center rounded-full"
              >
                <X className="size-3" />
              </button>
            ) : (
              !mobileHome && (
                <button
                  type="button"
                  onClick={onOpenPalette}
                  title={t('app.commandPalette')}
                  aria-label={t('app.openCommandPalette')}
                  className="bg-foreground/[0.06] text-muted-foreground/75 hover:bg-foreground/[0.12] hover:text-foreground inline-flex h-[18px] shrink-0 items-center rounded-full px-1.5 font-mono text-[10px] leading-none transition-colors"
                >
                  ⌘K
                </button>
              )
            )}
          </div>

          {!mobileHome && (
            <button
              type="button"
              data-new-tab-trigger=""
              onClick={() => setNewOpen((v) => !v)}
              title={t('sidebar.newTrigger')}
              aria-label={t('sidebar.newTrigger')}
              className="bg-white/90 hover:bg-white dark:bg-white/[0.07] dark:hover:bg-white/[0.13] text-foreground border-black/[0.08] dark:border-white/[0.08] flex size-8 shrink-0 items-center justify-center rounded-full border shadow-2xs dark:shadow-none transition-colors cursor-pointer"
            >
              <Plus className="size-3.5" />
            </button>
          )}
        </div>

        {!mobileHome && (
          <button
            type="button"
            onClick={() => {
              if (onOpenOverview) onOpenOverview()
              else appStore.setMainView(snap.mainView === 'overview' ? 'workspace' : 'overview')
              if (mobile) onAfterSelect?.()
            }}
            aria-pressed={snap.mainView === 'overview'}
            className={cn(
              'flex h-8 w-full items-center gap-2 rounded-[8px] px-2.5 text-[13px] transition-colors cursor-pointer',
              snap.mainView === 'overview'
                ? 'bg-[var(--onyx-selected)] text-foreground font-medium'
                : 'text-muted-foreground hover:bg-[var(--onyx-selected)]/65 hover:text-foreground',
            )}
          >
            <LayoutGrid className="size-3.5 shrink-0" />
            <span>{t('app.overview')}</span>
            <span className="ml-auto flex items-center gap-1.5">
              {(needsYou || doneSomewhere) && (
                <span
                  className={cn('size-1.5 shrink-0 rounded-full', needsYou && 'kore-blink')}
                  style={{ background: needsYou ? 'var(--st-waiting)' : 'var(--st-done)' }}
                  aria-hidden
                />
              )}
              <span className="text-muted-foreground/65 font-mono text-[11px] tabular-nums">
                {snap.model.sessions.length || allSessions.length}
              </span>
            </span>
          </button>
        )}

        <SidebarFilterControls
          groupBy={snap.prefs.sidebarGroupBy}
          nodeFilter={snap.nodeFilter}
          nodes={nodes}
          unreachable={unreachable}
          totalSessions={allSessions.length}
          defaultNodeIp={defaultNodeIp}
          activityBadge={activityBadge}
        />
      </div>

      <NewTerminalPopover
        open={newOpen}
        onClose={() => setNewOpen(false)}
        mobile={mobile}
        onAfterAction={mobile ? onAfterSelect : undefined}
      />

      <div className={cn('scrollbar-sleek min-h-0 flex-1 overflow-y-auto pb-2', mobileHome ? 'px-3.5' : 'px-2')}>
        {snap.prefs.sidebarGroupBy === 'activity' ? (
          <SidebarActivityList
            model={snap.model}
            searchQuery={snap.searchQuery}
            onAfterSelect={onAfterSelect}
          />
        ) : snap.prefs.sidebarGroupBy === 'workspace' && (snap.v21Ready || snap.model.sessions.length > 0) ? (
          <SidebarSessionTree
            model={snap.model}
            searchQuery={snap.searchQuery}
            mobileHome={mobileHome}
            hostLabel={appStore.nodeLabel(defaultNodeIp)}
            onAfterSelect={onAfterSelect}
          />
        ) : (
          <SidebarGroupList
            groups={groups}
            groupBy={legacyGroupBy}
            searchQuery={snap.searchQuery}
            multiHost={multiHost}
            mobile={mobile}
            mobileHome={mobileHome}
            collapsed={collapsed}
            activeTermKey={activeTermKey}
            activityMap={activityMap}
            seenSeqs={snap.seenSeqs}
            confirmKill={confirmKill}
            killingKey={killingKey}
            onToggleCollapse={(k) => setCollapsed((m) => ({ ...m, [k]: !m[k] }))}
            onOpenNew={() => setNewOpen(true)}
            onOpenOverview={onOpenOverview}
            onOpenSession={openSession}
            onAfterSelect={onAfterSelect}
            onOpenShare={onOpenShare}
            onAskKill={(k) => setConfirmKill(k)}
            onConfirmKill={(s) => void handleKill(s)}
            onCancelKill={() => setConfirmKill(null)}
          />
        )}
      </div>

      <div
        className={cn(
          'safe-bottom text-muted-foreground flex shrink-0 items-center gap-1 pt-1.5',
          mobileHome ? 'border-border/40 border-t px-3.5 pb-1.5' : 'px-2',
        )}
      >
        <button
          type="button"
          onClick={() => { if (mobile) onAfterSelect?.(); onOpenSettings() }}
          aria-label={t('app.settings')}
          className="text-muted-foreground hover:bg-[var(--worktree-sidebar-accent)] hover:text-foreground inline-flex h-8 shrink-0 items-center gap-1.5 rounded-lg px-2 text-[13px] font-normal transition-colors cursor-pointer"
        >
          <Settings className="size-4 shrink-0" />
          <span>{t('app.settings')}</span>
        </button>

        {!mobileHome && (
          <button
            type="button"
            onClick={() => { if (mobile) onAfterSelect?.(); onOpenHosts() }}
            title={t('app.hostsAndTunnels')}
            aria-label={t('app.hostsAndTunnels')}
            className="text-muted-foreground hover:bg-[var(--worktree-sidebar-accent)] hover:text-foreground flex size-8 shrink-0 items-center justify-center rounded-lg transition-colors cursor-pointer"
          >
            <Server className="size-4" />
          </button>
        )}

        <button
          type="button"
          onClick={() => { if (mobile) onAfterSelect?.(); onOpenSettings() }}
          title={health.title}
          aria-label={health.title}
          className="text-muted-foreground hover:bg-[var(--worktree-sidebar-accent)] hover:text-foreground ml-auto inline-flex h-7 min-w-0 max-w-[126px] items-center gap-1.5 rounded-full px-2 font-mono text-[11px] tabular-nums transition-colors cursor-pointer"
        >
          <span className={cn('size-1.5 shrink-0 rounded-full', health.dotClass)} aria-hidden />
          <span className="truncate">{health.label}</span>
        </button>
      </div>

      {!mobile && (
        <div
          role="separator"
          aria-orientation="vertical"
          aria-label={t('app.resizeSidebar')}
          data-dragging={resizing ? 'true' : undefined}
          onPointerDown={startResize}
          onDoubleClick={() => appStore.setSidebarWidth(DEFAULT_W)}
          title={t('app.resizeSidebarHint')}
          className="shell-sidebar-resizer -right-[2px]"
        />
      )}
    </aside>
  )
}
