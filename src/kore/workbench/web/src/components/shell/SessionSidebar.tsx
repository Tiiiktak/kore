import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import {
  ChevronRight,
  Columns2,
  Folder,
  FolderOpen,
  FolderPlus,
  Import,
  Keyboard,
  LayoutGrid,
  Loader2,
  MessageSquare,
  MoreHorizontal,
  PanelLeftClose,
  Pencil,
  Pin,
  PinOff,
  Plus,
  Search,
  Server,
  Terminal,
  Trash2,
  X,
} from 'lucide-react'
import { toast } from 'sonner'
import { Button } from '@/components/ui/button'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'
import { BrandMark } from '@/components/BrandMark'
import { openCommandPalette } from '@/components/CommandPalette'
import { Hint } from '@/components/Hint'
import { SettingsMenu } from '@/components/SettingsMenu'
import { StatusDot } from '@/components/StatusDot'
import { useQuickTerminal } from '@/hooks/useQuickTerminal'
import { useStars } from '@/hooks/useStars'
import { useSysinfo } from '@/hooks/useSysinfo'
import { kFsRoots, kPost, type NodeMetrics } from '@/lib/api'
import {
  buildNodes,
  emptyLabels,
  nodeName,
  nodeOrder,
  sessKey,
  sessName,
  sessionStopConfirmText,
} from '@/lib/kore'
import { KORE_SESSION_MIME, type SessionDragPayload } from '@/lib/pane/dnd'
import { paneStore, usePaneState } from '@/lib/pane/store'
import {
  buildProjectGroups,
  projectBaseName,
  projectsStore,
  useProjectsState,
  type ProjectGroup,
} from '@/lib/projects'
import { useRosterCtx } from '@/lib/roster-context'
import { effectiveState, markActed, useSeenVersion } from '@/lib/seen'
import type { Session } from '@/lib/types'
import { openNewSessionDialog, setUi } from '@/lib/ui'
import { cn } from '@/lib/utils'
import { AddProjectDialog } from './AddProjectDialog'

const MIN_W = 228
const MAX_W = 420

function nodeHealthInfo(sys?: NodeMetrics): { level: 0 | 1 | 2; title: string } | null {
  if (!sys) return null
  const parts: string[] = []
  let level: 0 | 1 | 2 = 0
  const bump = (l: 0 | 1 | 2) => {
    if (l > level) level = l
  }
  if (sys.load1 != null) {
    const ratio = sys.cpus ? sys.load1 / sys.cpus : 0
    bump(ratio >= 1.5 ? 2 : ratio >= 1 ? 1 : 0)
    parts.push(`负载 ${sys.load1.toFixed(1)}${sys.cpus ? '/' + sys.cpus : ''}`)
  }
  if (sys.mem_total_kb) {
    const pct = Math.round((100 * (sys.mem_total_kb - (sys.mem_avail_kb ?? 0))) / sys.mem_total_kb)
    bump(pct >= 90 ? 2 : pct >= 75 ? 1 : 0)
    parts.push(`内存 ${pct}%`)
  }
  if (sys.disk_total_kb) {
    const pct = Math.round((100 * (sys.disk_used_kb ?? 0)) / sys.disk_total_kb)
    bump(pct >= 90 ? 2 : pct >= 75 ? 1 : 0)
    parts.push(`磁盘 ${pct}%`)
  }
  if (sys.gpus?.length) {
    const avg = Math.round(sys.gpus.reduce((a, g) => a + g.util, 0) / sys.gpus.length)
    bump(avg >= 90 ? 2 : avg >= 75 ? 1 : 0)
    parts.push(`GPU ${avg}%×${sys.gpus.length}`)
  }
  if (!parts.length) return null
  return { level, title: parts.join(' · ') }
}

function providerMicroLabel(provider?: string): string {
  const p = (provider || 'shell').toLowerCase()
  if (p === 'antigravity') return 'agy'
  return p.slice(0, 8)
}

export function SessionSidebar({
  mobile = false,
  onAfterSelect,
  onOpenShortcuts,
}: {
  mobile?: boolean
  onAfterSelect?: () => void
  onOpenShortcuts?: () => void
}) {
  const pane = usePaneState()
  const projState = useProjectsState()
  const { stars, toggle: toggleStar } = useStars()
  useSeenVersion()
  const { roster, loading, error, refreshing, refresh, fetchedAt } = useRosterCtx()
  const sysinfo = useSysinfo()
  const quickTerm = useQuickTerminal()
  const [filter, setFilter] = useState('')
  const [openMenuKey, setOpenMenuKey] = useState<string | null>(null)
  const [addProjOpen, setAddProjOpen] = useState(false)
  const [draggingResize, setDraggingResize] = useState(false)
  const [killTarget, setKillTarget] = useState<{ session: Session; displayName: string } | null>(null)
  const [killing, setKilling] = useState(false)
  const startXRef = useRef(0)
  const startWRef = useRef(pane.leftWidth)

  const prefix = roster?.prefix || 'kore-'
  const labels = roster?.labels || emptyLabels
  const nodes = useMemo(() => buildNodes(roster?.nodes || []), [roster])
  const nodeIps = useMemo(
    () => Object.keys(nodes).sort((a, b) => (nodeOrder(a, nodes) < nodeOrder(b, nodes) ? -1 : 1)),
    [nodes],
  )
  // Exclude ephemeral scratch terminals so they never clutter the persistent sidebar
  const sessions = useMemo(
    () => (roster?.sessions ?? []).filter((s) => !s.ephemeral),
    [roster?.sessions],
  )

  const visible = paneStore.visibleSessionKeys()
  const activeTab = paneStore.activeTab()
  const activeSessionKey =
    activeTab && (activeTab.kind === 'chat' || activeTab.kind === 'terminal')
      ? `${activeTab.node_ip}/${activeTab.name}`
      : ''

  // Track which open mode ('chat' | 'terminal') each session currently has in open tabs
  const openViewBySession = useMemo(() => {
    const map = new Map<string, 'chat' | 'terminal'>()
    for (const tab of Object.values(pane.tabs)) {
      if (tab.kind === 'chat' || tab.kind === 'terminal') {
        map.set(`${tab.node_ip}/${tab.name}`, tab.kind)
      }
    }
    return map
  }, [pane.tabs])

  const effectiveNodeFilter =
    projState.nodeFilter && nodes[projState.nodeFilter] ? projState.nodeFilter : ''

  const filteredSessions = useMemo(() => {
    const q = filter.trim().toLowerCase()
    return sessions.filter((s) => {
      if (effectiveNodeFilter && s.node_ip !== effectiveNodeFilter) return false
      if (!q) return true
      const displayName = sessName(s, labels, prefix)
      const nLabel = nodeName(s.node_ip, nodes, labels)
      const pName = projectBaseName(s.live_cwd || s.cwd)
      const hay = `${displayName} ${s.name} ${s.provider || ''} ${nLabel} ${s.node_ip} ${pName} ${s.live_cwd || s.cwd || ''}`.toLowerCase()
      return hay.includes(q)
    })
  }, [sessions, effectiveNodeFilter, filter, labels, prefix, nodes])

  const pinnedSessions = useMemo(
    () => filteredSessions.filter((s) => stars.has(sessKey(s))),
    [filteredSessions, stars],
  )

  const projectGroups = useMemo(() => {
    const q = filter.trim().toLowerCase()
    const all = buildProjectGroups(
      filteredSessions,
      nodes,
      labels,
      projState.savedProjects,
      projState.pinnedProjects,
    )
    return all.filter((g) => {
      if (effectiveNodeFilter && g.node_ip !== effectiveNodeFilter) return false
      if (!q) return true
      if (g.items.length > 0) return true
      return `${g.name} ${g.cwd} ${g.nodeLabel}`.toLowerCase().includes(q)
    })
  }, [
    filteredSessions,
    nodes,
    labels,
    projState.savedProjects,
    projState.pinnedProjects,
    effectiveNodeFilter,
    filter,
  ])

  const nodeGroups = useMemo(() => {
    const byNode = new Map<string, Session[]>()
    for (const s of filteredSessions) {
      let arr = byNode.get(s.node_ip)
      if (!arr) byNode.set(s.node_ip, (arr = []))
      arr.push(s)
    }
    return [...byNode.keys()]
      .sort((a, b) => (nodeOrder(a, nodes) < nodeOrder(b, nodes) ? -1 : 1))
      .map((ip) => ({
        ip,
        label: nodeName(ip, nodes, labels),
        self: !!nodes[ip]?.self,
        color: nodes[ip]?.color || 'var(--muted-foreground)',
        items: byNode.get(ip)!,
      }))
  }, [filteredSessions, nodes, labels])

  const openSession = useCallback(
    (s: Session, opts?: { kind?: 'chat' | 'terminal'; split?: 'right' | 'down' }) => {
      const st = effectiveState(s, paneStore.visibleSessionKeys(), fetchedAt)
      if (st === 'waiting') {
        markActed(sessKey(s))
        refresh()
      }
      const displayName = sessName(s, labels, prefix)
      const nLabel = nodeName(s.node_ip, nodes, labels)
      paneStore.setMainMode('workbench')
      paneStore.openSession(
        {
          node_ip: s.node_ip,
          name: s.name,
          writable: s.writable,
          label: displayName,
          node: nLabel,
          provider: s.provider,
          runtime: s.runtime,
          kind: opts?.kind,
          defaultKind: s.default_view,
        },
        opts?.split ? { split: opts.split } : undefined,
      )
      onAfterSelect?.()
    },
    [fetchedAt, labels, nodes, onAfterSelect, prefix, refresh],
  )

  const openFilesAt = useCallback(
    (nodeIp: string, rawPath?: string) => {
      const nLabel = nodeName(nodeIp, nodes, labels)
      const directCwd = rawPath && rawPath.startsWith('/') ? rawPath : ''
      paneStore.setMainMode('workbench')
      if (directCwd) {
        paneStore.openFiles({ node_ip: nodeIp, root: directCwd, path: directCwd, nodeName: nLabel })
        onAfterSelect?.()
        return
      }
      void kFsRoots(nodeIp)
        .then((res) => {
          const first = res.ok && res.roots?.length ? res.roots[0].path : '/'
          paneStore.openFiles({ node_ip: nodeIp, root: first, path: first, nodeName: nLabel })
        })
        .catch(() => {
          paneStore.openFiles({ node_ip: nodeIp, root: '/', path: '/', nodeName: nLabel })
        })
      onAfterSelect?.()
    },
    [labels, nodes, onAfterSelect],
  )

  const spawnProjectTerminal = useCallback(
    (proj: ProjectGroup) => {
      const hasOpenTabs = Object.keys(paneStore.get().tabs).length > 0
      void quickTerm
        .spawn({
          nodeIp: proj.node_ip,
          cwd: proj.cwd,
          split: !mobile && hasOpenTabs && paneStore.get().mainMode === 'workbench' ? 'right' : undefined,
          ephemeral: true,
        })
        .then((ok) => {
          if (ok && mobile) onAfterSelect?.()
        })
    },
    [mobile, onAfterSelect, quickTerm],
  )

  const confirmKill = async () => {
    if (!killTarget || killing) return
    setKilling(true)
    try {
      await kPost('stop', { node_ip: killTarget.session.node_ip, name: killTarget.session.name })
      toast('已结束会话', { description: killTarget.displayName })
      setKillTarget(null)
      setTimeout(refresh, 1200)
    } catch (e) {
      toast.error('结束失败', { description: (e as Error).message })
    } finally {
      setKilling(false)
    }
  }

  // Smooth horizontal drag resizer
  useEffect(() => {
    if (!draggingResize) return
    const onMove = (e: PointerEvent) => {
      const next = Math.max(MIN_W, Math.min(MAX_W, Math.round(startWRef.current + (e.clientX - startXRef.current))))
      paneStore.setLeftWidth(next)
    }
    const onUp = () => setDraggingResize(false)
    window.addEventListener('pointermove', onMove)
    window.addEventListener('pointerup', onUp)
    window.addEventListener('pointercancel', onUp)
    return () => {
      window.removeEventListener('pointermove', onMove)
      window.removeEventListener('pointerup', onUp)
      window.removeEventListener('pointercancel', onUp)
    }
  }, [draggingResize])

  const totalSessions = sessions.length
  const needsYou = sessions.some((s) => effectiveState(s, visible, fetchedAt) === 'waiting')
  const doneSomewhere = !needsYou && sessions.some((s) => effectiveState(s, visible, fetchedAt) === 'done')
  const version = roster?.version || ''
  const versionLabel = version ? (version.startsWith('v') ? version : `v${version}`) : '状态'
  const hasDegradedNodes = Boolean(
    roster?.stale || (roster?.unreachable_nodes && roster.unreachable_nodes.length > 0),
  )
  const healthDotCls = error
    ? 'bg-[var(--bad)]'
    : hasDegradedNodes
      ? 'bg-[var(--warn)]'
      : 'bg-[var(--ok)]'
  const healthHint = error
    ? `连接异常 · ${error}`
    : hasDegradedNodes
      ? `部分节点离线或数据过期${version ? ` · ${versionLabel}` : ''}`
      : version
        ? `版本与集群状态 · ${versionLabel}`
        : '版本与集群状态'

  const renderSessionRow = (
    s: Session,
    opts: { scopeId: string; showProjectMeta?: boolean; showNodeMeta?: boolean; indent?: boolean },
  ) => {
    const key = sessKey(s)
    const menuId = `${opts.scopeId}:${key}`
    const st = effectiveState(s, visible, fetchedAt)
    const displayName = sessName(s, labels, prefix)
    const nLabel = nodeName(s.node_ip, nodes, labels)
    const nColor = nodes[s.node_ip]?.color
    const isActive = pane.mainMode === 'workbench' && activeSessionKey === key
    const isVisibleElsewhere = !isActive && visible.has(key)
    const menuOpen = openMenuKey === menuId
    const isPinned = stars.has(key)
    const pTag = providerMicroLabel(s.provider)
    const openView = openViewBySession.get(key)
    const cwdBase = projectBaseName(s.live_cwd || s.cwd)
    const subParts: string[] = []
    if (opts.showProjectMeta && cwdBase && cwdBase !== displayName) subParts.push(cwdBase)
    if (opts.showNodeMeta && nodeIps.length > 1) subParts.push(nLabel)
    subParts.push(s.name)
    const subLine = subParts.join(' · ')
    const preferredKind: 'chat' | 'terminal' =
      s.runtime === 'structured'
        ? 'chat'
        : s.default_view === 'chat'
          ? 'chat'
          : 'terminal'

    return (
      <div
        key={menuId}
        role="button"
        tabIndex={0}
        draggable={!mobile}
        onDragStart={(e) => {
          const payload: SessionDragPayload = {
            node_ip: s.node_ip,
            name: s.name,
            label: displayName,
            node: nLabel,
            writable: s.writable,
            provider: s.provider,
            runtime: s.runtime,
            preferredKind,
          }
          e.dataTransfer.setData(KORE_SESSION_MIME, JSON.stringify(payload))
          e.dataTransfer.effectAllowed = 'copyMove'
        }}
        onClick={() => openSession(s)}
        onKeyDown={(e) => {
          if (e.target === e.currentTarget && (e.key === 'Enter' || e.key === ' ')) {
            e.preventDefault()
            openSession(s)
          }
        }}
        title={`${displayName} (${s.name}) · ${nLabel} · ${s.live_cwd || s.cwd || '~'} · 拖拽到面板边缘可分屏`}
        data-menu-open={menuOpen ? 'true' : undefined}
        className={cn(
          'group relative flex min-h-[38px] cursor-pointer items-center gap-2 rounded-[8px] py-1.5 pr-2 text-[13px] transition-colors',
          opts.indent ? 'pl-5' : 'pl-2.5',
          isActive
            ? 'bg-[var(--onyx-selected)] text-foreground font-medium'
            : menuOpen
              ? 'bg-[var(--onyx-selected)]/75 text-foreground'
              : isVisibleElsewhere
                ? 'text-foreground/90 hover:bg-[var(--onyx-selected)]/65'
                : 'text-foreground/78 hover:bg-[var(--onyx-selected)]/65 hover:text-foreground',
        )}
      >
        <StatusDot state={st} />
        <div className="flex min-w-0 flex-1 flex-col">
          <div className="flex items-center gap-1.5">
            <span className="min-w-0 truncate leading-4.5">{displayName}</span>
            {opts.showNodeMeta && nodeIps.length > 1 && nColor && (
              <span
                className="size-1.5 shrink-0 rounded-full opacity-75"
                style={{ background: nColor }}
                title={nLabel}
                aria-hidden
              />
            )}
          </div>
          <span className="text-muted-foreground/65 truncate font-mono text-[10.5px] leading-3.5">
            {subLine}
          </span>
        </div>

        {/* Quiet status/view + provider badge (fades smoothly to `...` on hover) */}
        <span
          data-menu-open={menuOpen ? 'true' : undefined}
          className="text-muted-foreground/60 pointer-events-none flex shrink-0 items-center gap-1 font-mono text-[10.5px] tracking-tight transition-opacity duration-100 group-hover:opacity-0 group-focus-within:opacity-0 data-[menu-open=true]:opacity-0 touch:opacity-0"
        >
          {openView === 'chat' && <MessageSquare className="size-3 text-[var(--claude)]" />}
          {openView === 'terminal' && <Terminal className="size-3 text-muted-foreground/80" />}
          <span>{pTag}</span>
        </span>

        {/* Single calm `...` action menu (always mounted so Radix anchor stays rock-solid) */}
        <DropdownMenu
          open={menuOpen}
          onOpenChange={(open) => setOpenMenuKey(open ? menuId : null)}
        >
          <DropdownMenuTrigger asChild>
            <button
              type="button"
              aria-label="更多操作"
              data-menu-open={menuOpen ? 'true' : undefined}
              onClick={(e) => e.stopPropagation()}
              onPointerDown={(e) => e.stopPropagation()}
              className="text-muted-foreground hover:bg-foreground/10 hover:text-foreground absolute top-1/2 right-1.5 flex size-6 -translate-y-1/2 items-center justify-center rounded-md opacity-0 transition-opacity duration-100 group-hover:opacity-100 group-focus-within:opacity-100 data-[menu-open=true]:opacity-100 touch:opacity-100"
            >
              <MoreHorizontal className="size-3.5" />
            </button>
          </DropdownMenuTrigger>
          <DropdownMenuContent
            align="end"
            sideOffset={4}
            className="w-44"
            onClick={(e) => e.stopPropagation()}
          >
            <DropdownMenuItem onSelect={() => toggleStar(key)}>
              {isPinned ? <PinOff className="size-3.5" /> : <Pin className="size-3.5" />}
              {isPinned ? '取消置顶' : '置顶会话'}
            </DropdownMenuItem>
            <DropdownMenuSeparator />
            {s.provider !== 'shell' && (
              <DropdownMenuItem onSelect={() => openSession(s, { kind: 'chat' })}>
                <MessageSquare className="size-3.5" /> 在对话中打开
              </DropdownMenuItem>
            )}
            {s.runtime !== 'structured' && (
              <DropdownMenuItem onSelect={() => openSession(s, { kind: 'terminal' })}>
                <Terminal className="size-3.5" /> 在终端中打开
              </DropdownMenuItem>
            )}
            {!mobile && (
              <DropdownMenuItem onSelect={() => openSession(s, { split: 'right' })}>
                <Columns2 className="size-3.5" /> 右侧分屏打开
              </DropdownMenuItem>
            )}
            <DropdownMenuSeparator />
            <DropdownMenuItem
              onSelect={() =>
                setUi({
                  rename: {
                    kind: 'session',
                    key,
                    current: labels.sessions[key]?.name || '',
                    placeholder: s.name,
                  },
                })
              }
            >
              <Pencil className="size-3.5" /> 重命名
            </DropdownMenuItem>
            <DropdownMenuItem onSelect={() => openFilesAt(s.node_ip, s.live_cwd || s.cwd)}>
              <FolderOpen className="size-3.5" /> 浏览文件
            </DropdownMenuItem>
            <DropdownMenuSeparator />
            <DropdownMenuItem
              variant="destructive"
              onSelect={() => setKillTarget({ session: s, displayName })}
            >
              <Trash2 className="size-3.5" /> 结束会话
            </DropdownMenuItem>
          </DropdownMenuContent>
        </DropdownMenu>
      </div>
    )
  }

  return (
    <aside
      aria-label="会话列表"
      style={mobile ? undefined : { width: Math.max(MIN_W, Math.min(MAX_W, pane.leftWidth)) }}
      className={cn(
        'bg-[var(--worktree-sidebar)] relative flex shrink-0 flex-col select-none',
        mobile ? 'border-[var(--worktree-sidebar-border)] h-full w-full border-r' : 'h-full',
      )}
    >
      {/* Top brand bar — seamless 40px Antigravity header */}
      <div className="flex h-[var(--chrome-header-h)] shrink-0 items-center justify-between px-3">
        <div className="flex items-center gap-2">
          <BrandMark animate="hover" className="size-4 shrink-0 text-[var(--claude)]" />
          <span className="text-foreground font-mono text-[14px] font-semibold tracking-tight">kore</span>
        </div>
        {!mobile && (
          <Hint label="折叠左侧栏 (⌘B)" side="bottom">
            <button
              type="button"
              onClick={() => paneStore.setLeftOpen(false)}
              aria-label="折叠左侧栏"
              className="text-muted-foreground hover:bg-[var(--worktree-sidebar-accent)] hover:text-foreground flex size-7 items-center justify-center rounded-lg transition-colors"
            >
              <PanelLeftClose className="size-4" />
            </button>
          </Hint>
        )}
      </div>

      {/* Error status strip */}
      {error && (
        <div
          role="alert"
          className="bg-[var(--bad-bg)] text-[var(--bad)] border-[var(--bad)]/20 flex shrink-0 items-center gap-2 border-b px-3 py-2 text-xs"
        >
          <span className="min-w-0 flex-1 truncate" title={error}>
            {error}
          </span>
          <button
            type="button"
            onClick={refresh}
            disabled={refreshing}
            className="border-[var(--bad)]/30 hover:bg-[var(--bad)]/10 shrink-0 rounded border px-2 py-0.5 text-xs font-medium transition-colors disabled:opacity-50"
          >
            重试
          </button>
        </div>
      )}

      {/* Primary actions, search, Overview & Grouping bar */}
      <div className="flex shrink-0 flex-col gap-1.5 px-2 pt-1 pb-2">
        <div className="flex items-center gap-1.5">
          <button
            type="button"
            onClick={() => {
              if (mobile) onAfterSelect?.()
              openNewSessionDialog()
            }}
            aria-label="新建会话"
            className="bg-white/90 hover:bg-white dark:bg-white/[0.047] dark:hover:bg-white/[0.08] text-foreground border-black/[0.08] dark:border-white/[0.06] flex h-8 flex-1 items-center gap-2 rounded-[8px] border px-2.5 text-[13px] font-medium shadow-2xs dark:shadow-none transition-colors"
          >
            <Plus className="size-3.5 shrink-0" />
            <span>新建会话</span>
          </button>
          <Hint label="接管已有 tmux 会话" side="bottom">
            <button
              type="button"
              onClick={() => {
                if (mobile) onAfterSelect?.()
                setUi({ adopt: true })
              }}
              aria-label="接管已有 tmux 会话"
              className="text-muted-foreground hover:bg-[var(--onyx-selected)] hover:text-foreground border-black/[0.08] dark:border-white/[0.06] bg-white/70 dark:bg-white/[0.03] flex size-8 shrink-0 items-center justify-center rounded-[8px] border transition-colors"
            >
              <Import className="size-3.5" />
            </button>
          </Hint>
        </div>

        <div className="bg-foreground/[0.035] hover:bg-foreground/[0.055] focus-within:bg-foreground/[0.06] focus-within:border-border/80 relative flex h-8 items-center gap-2 rounded-lg border border-transparent px-2.5 transition-colors">
          <Search className="text-muted-foreground/60 size-3.5 shrink-0" />
          <input
            value={filter}
            onChange={(e) => setFilter(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Escape' && filter) {
                e.preventDefault()
                e.stopPropagation()
                setFilter('')
              }
            }}
            placeholder="搜索项目或会话…"
            aria-label="筛选会话"
            className="text-foreground placeholder:text-muted-foreground/60 min-w-0 flex-1 bg-transparent text-[16px] sm:text-[13px] outline-none"
          />
          {filter && (
            <button
              type="button"
              onClick={() => setFilter('')}
              aria-label="清除筛选"
              className="text-muted-foreground hover:text-foreground flex size-5 shrink-0 items-center justify-center rounded"
            >
              <X className="size-3.5" />
            </button>
          )}
          <Hint label="命令面板 (⌘K)" side="bottom">
            <button
              type="button"
              onClick={openCommandPalette}
              aria-label="打开命令面板"
              className="bg-foreground/[0.05] text-muted-foreground/75 hover:bg-foreground/[0.1] hover:text-foreground inline-flex h-5 shrink-0 items-center rounded px-1.5 font-mono text-[10.5px] leading-none transition-colors"
            >
              ⌘K
            </button>
          </Hint>
        </div>

        <button
          type="button"
          onClick={() => {
            paneStore.setMainMode(pane.mainMode === 'overview' ? 'workbench' : 'overview')
            if (mobile) onAfterSelect?.()
          }}
          aria-pressed={pane.mainMode === 'overview'}
          className={cn(
            'flex h-8 w-full items-center gap-2 rounded-[8px] px-2.5 text-[13px] transition-colors',
            pane.mainMode === 'overview'
              ? 'bg-[var(--onyx-selected)] text-foreground font-medium'
              : 'text-muted-foreground hover:bg-[var(--onyx-selected)]/65 hover:text-foreground',
          )}
        >
          <LayoutGrid className="size-3.5 shrink-0" />
          <span>总览</span>
          <span className="ml-auto flex items-center gap-1.5">
            {(needsYou || doneSomewhere) && (
              <span
                className={cn('size-1.5 shrink-0 rounded-full', needsYou && 'kore-blink')}
                style={{ background: needsYou ? 'var(--st-waiting)' : 'var(--st-done)' }}
                aria-label={needsYou ? '有会话需要你回复' : '有会话刚完成'}
              />
            )}
            <span className="text-muted-foreground/65 font-mono text-[11px] tabular-nums">
              {totalSessions}
            </span>
          </span>
        </button>

        {/* Compact grouping toggle (按项目 | 按机器) + machine filter + Add Project */}
        <div className="flex items-center justify-between gap-1 pt-0.5">
          <div
            role="group"
            aria-label="侧栏分组方式"
            className="agy-onyx-well inline-flex h-6.5 items-center rounded-[7px] p-0.5 text-[11.5px]"
          >
            <button
              type="button"
              aria-pressed={projState.groupMode === 'project'}
              onClick={() => projectsStore.setGroupMode('project')}
              className={cn(
                'inline-flex h-5 items-center rounded-[5px] px-2 transition-colors',
                projState.groupMode === 'project'
                  ? 'agy-onyx-key text-foreground font-medium'
                  : 'text-muted-foreground hover:text-foreground',
              )}
            >
              按项目
            </button>
            <button
              type="button"
              aria-pressed={projState.groupMode === 'node'}
              onClick={() => projectsStore.setGroupMode('node')}
              className={cn(
                'inline-flex h-5 items-center rounded-[5px] px-2 transition-colors',
                projState.groupMode === 'node'
                  ? 'agy-onyx-key text-foreground font-medium'
                  : 'text-muted-foreground hover:text-foreground',
              )}
            >
              按机器
            </button>
          </div>

          <div className="flex items-center gap-0.5">
            {nodeIps.length > 1 && (
              <DropdownMenu>
                <DropdownMenuTrigger asChild>
                  <button
                    type="button"
                    aria-label="按机器筛选"
                    className={cn(
                      'hover:bg-[var(--onyx-selected)] inline-flex h-6.5 max-w-[84px] items-center gap-1 rounded-[7px] px-1.5 text-[11px] transition-colors',
                      effectiveNodeFilter
                        ? 'bg-[var(--onyx-selected)] text-foreground font-medium'
                        : 'text-muted-foreground hover:text-foreground',
                    )}
                  >
                    {effectiveNodeFilter && (
                      <span
                        className="size-1.5 shrink-0 rounded-full"
                        style={{ background: nodes[effectiveNodeFilter]?.color }}
                        aria-hidden
                      />
                    )}
                    <span className="truncate">
                      {effectiveNodeFilter ? nodeName(effectiveNodeFilter, nodes, labels) : '全部机器'}
                    </span>
                  </button>
                </DropdownMenuTrigger>
                <DropdownMenuContent align="end" className="w-40">
                  <DropdownMenuItem onSelect={() => projectsStore.setNodeFilter('')}>
                    全部机器 ({totalSessions})
                  </DropdownMenuItem>
                  <DropdownMenuSeparator />
                  {nodeIps.map((ip) => (
                    <DropdownMenuItem key={ip} onSelect={() => projectsStore.setNodeFilter(ip)}>
                      <span
                        className="size-2 shrink-0 rounded-full"
                        style={{ background: nodes[ip]?.color }}
                        aria-hidden
                      />
                      <span className="truncate">{nodeName(ip, nodes, labels)}</span>
                    </DropdownMenuItem>
                  ))}
                </DropdownMenuContent>
              </DropdownMenu>
            )}

            <Hint label="添加项目文件夹" side="bottom">
              <button
                type="button"
                aria-label="添加项目"
                onClick={() => setAddProjOpen(true)}
                className="text-muted-foreground hover:bg-[var(--onyx-selected)] hover:text-foreground flex size-6.5 items-center justify-center rounded-[7px] transition-colors"
              >
                <FolderPlus className="size-3.5" />
              </button>
            </Hint>
          </div>
        </div>
      </div>

      {/* Scrollable Pinned + Projects / Machines list */}
      <div className="scrollbar-sleek min-h-0 flex-1 overflow-y-auto px-2 pb-2">
        {loading && !roster ? (
          <div className="flex flex-col gap-1.5 px-1 pt-1" aria-busy="true" aria-label="正在加载会话列表">
            {[
              { title: 'w-28', sub: 'w-20' },
              { title: 'w-24', sub: 'w-24' },
              { title: 'w-32', sub: 'w-16' },
              { title: 'w-20', sub: 'w-20' },
            ].map((sk, idx) => (
              <div
                key={idx}
                className="flex min-h-10 animate-pulse items-center gap-2 rounded-md px-2 py-1"
              >
                <span className="bg-foreground/10 size-2 shrink-0 rounded-full" />
                <div className="flex min-w-0 flex-1 flex-col gap-1.5">
                  <span className={cn('bg-foreground/10 h-2.5 rounded', sk.title)} />
                  <span className={cn('bg-foreground/[0.06] h-2 rounded', sk.sub)} />
                </div>
              </div>
            ))}
          </div>
        ) : totalSessions === 0 && projState.savedProjects.length === 0 ? (
          <div className="flex flex-col items-center gap-2 px-3 py-8 text-center">
            <div className="text-muted-foreground text-xs">暂无运行中的会话</div>
            <div className="flex items-center gap-1.5">
              <Button size="sm" className="h-7 text-xs" onClick={() => openNewSessionDialog()}>
                <Plus className="size-3.5" />
                新建
              </Button>
              <Button size="sm" variant="outline" className="h-7 text-xs" onClick={() => setAddProjOpen(true)}>
                添加项目
              </Button>
            </div>
          </div>
        ) : (
          <div className="flex flex-col gap-3">
            {/* Pinned Sessions section (Antigravity Pinned Conversations style) */}
            {pinnedSessions.length > 0 && (
              <div className="flex flex-col gap-0.5">
                <div className="text-muted-foreground/75 flex h-6 items-center gap-1.5 px-2 text-[11px] font-medium tracking-wide">
                  <Pin className="size-3 shrink-0 opacity-75" />
                  <span>置顶</span>
                  <span className="text-muted-foreground/50 ml-auto font-mono text-[10.5px] tabular-nums">
                    {pinnedSessions.length}
                  </span>
                </div>
                <div className="flex flex-col gap-0.5">
                  {pinnedSessions.map((s) =>
                    renderSessionRow(s, {
                      scopeId: 'pin',
                      showProjectMeta: true,
                      showNodeMeta: true,
                    }),
                  )}
                </div>
              </div>
            )}

            {/* Main list: By Project (default, T3/Antigravity) OR By Machine */}
            {projState.groupMode === 'project' ? (
              projectGroups.length === 0 ? (
                <div className="text-muted-foreground px-3 py-6 text-center text-xs">没有匹配的项目或会话</div>
              ) : (
                projectGroups.map((proj) => {
                  const isCollapsed = !!projState.collapsed[proj.key] && !filter.trim()
                  const projMenuKey = `proj:${proj.key}`
                  const projMenuOpen = openMenuKey === projMenuKey

                  return (
                    <div key={proj.key} className="flex flex-col gap-0.5">
                      <div
                        data-menu-open={projMenuOpen ? 'true' : undefined}
                        className="group/proj relative flex h-7 w-full items-center gap-1 rounded-[7px] px-1.5 transition-colors hover:bg-[var(--onyx-selected)]/55"
                      >
                        <button
                          type="button"
                          onClick={() => projectsStore.toggleCollapse(proj.key)}
                          title={`${proj.name} · ${proj.nodeLabel} · ${proj.cwd}`}
                          className="text-foreground/85 hover:text-foreground flex min-w-0 flex-1 items-center gap-1.5 text-left text-[12px] font-medium"
                        >
                          <ChevronRight
                            className={cn(
                              'text-muted-foreground/70 size-3 shrink-0 transition-transform duration-150',
                              !isCollapsed && 'rotate-90',
                            )}
                          />
                          {proj.pinned ? (
                            <Pin className="text-[var(--claude)] size-3 shrink-0" />
                          ) : (
                            <Folder className="text-muted-foreground/75 size-3.5 shrink-0" />
                          )}
                          <span className="min-w-0 truncate">{proj.name}</span>
                          {nodeIps.length > 1 && (
                            <span className="text-muted-foreground/65 inline-flex shrink-0 items-center gap-1 rounded bg-foreground/[0.04] px-1 py-0.5 text-[10px] font-normal">
                              {proj.nodeColor && (
                                <span
                                  className="size-1.5 rounded-full"
                                  style={{ background: proj.nodeColor }}
                                  aria-hidden
                                />
                              )}
                              <span className="max-w-[54px] truncate">{proj.nodeLabel}</span>
                            </span>
                          )}
                        </button>

                        {/* Session count (fades out on hover to reveal quick actions) */}
                        <span className="text-muted-foreground/55 pointer-events-none shrink-0 pr-1 font-mono text-[10.5px] tabular-nums transition-opacity duration-100 group-hover/proj:opacity-0 group-focus-within/proj:opacity-0 data-[menu-open=true]:opacity-0 touch:opacity-0">
                          {proj.items.length}
                        </span>

                        {/* Project inline quick actions: [+ New Agent] [>_ New Terminal] [···] */}
                        <div
                          data-menu-open={projMenuOpen ? 'true' : undefined}
                          className="absolute top-1/2 right-1 flex -translate-y-1/2 items-center gap-0.5 rounded-md bg-[var(--worktree-sidebar)]/95 pl-1 opacity-0 transition-opacity duration-100 group-hover/proj:opacity-100 group-focus-within/proj:opacity-100 data-[menu-open=true]:opacity-100 touch:opacity-100"
                        >
                          <Hint label={`在 ${proj.name} 新建 Agent`} side="top">
                            <button
                              type="button"
                              aria-label={`在 ${proj.name} 新建 Agent`}
                              onClick={(e) => {
                                e.stopPropagation()
                                if (mobile) onAfterSelect?.()
                                openNewSessionDialog({
                                  node_ip: proj.node_ip,
                                  cwd: proj.cwd,
                                  provider: 'claude',
                                })
                              }}
                              className="text-muted-foreground hover:bg-foreground/10 hover:text-foreground flex size-5.5 items-center justify-center rounded-md transition-colors"
                            >
                              <Plus className="size-3.5" />
                            </button>
                          </Hint>
                          <Hint label={`在 ${proj.name} 新开终端`} side="top">
                            <button
                              type="button"
                              disabled={quickTerm.busy}
                              aria-label={`在 ${proj.name} 新开终端`}
                              onClick={(e) => {
                                e.stopPropagation()
                                spawnProjectTerminal(proj)
                              }}
                              className="text-muted-foreground hover:bg-foreground/10 hover:text-foreground flex size-5.5 items-center justify-center rounded-md transition-colors disabled:opacity-50"
                            >
                              {quickTerm.busy ? (
                                <Loader2 className="size-3 animate-spin" />
                              ) : (
                                <Terminal className="size-3" />
                              )}
                            </button>
                          </Hint>
                          <DropdownMenu
                            open={projMenuOpen}
                            onOpenChange={(open) => setOpenMenuKey(open ? projMenuKey : null)}
                          >
                            <DropdownMenuTrigger asChild>
                              <button
                                type="button"
                                aria-label="项目操作"
                                onClick={(e) => e.stopPropagation()}
                                className="text-muted-foreground hover:bg-foreground/10 hover:text-foreground flex size-5.5 items-center justify-center rounded-md transition-colors"
                              >
                                <MoreHorizontal className="size-3.5" />
                              </button>
                            </DropdownMenuTrigger>
                            <DropdownMenuContent align="end" sideOffset={4} className="w-44">
                              <DropdownMenuItem
                                onSelect={() => {
                                  if (mobile) onAfterSelect?.()
                                  openNewSessionDialog({
                                    node_ip: proj.node_ip,
                                    cwd: proj.cwd,
                                    provider: 'claude',
                                  })
                                }}
                              >
                                <Plus className="size-3.5" /> 新建 Agent
                              </DropdownMenuItem>
                              <DropdownMenuItem onSelect={() => spawnProjectTerminal(proj)}>
                                <Terminal className="size-3.5" /> 新开独立终端
                              </DropdownMenuItem>
                              <DropdownMenuItem onSelect={() => openFilesAt(proj.node_ip, proj.cwd)}>
                                <FolderOpen className="size-3.5" /> 浏览项目文件
                              </DropdownMenuItem>
                              <DropdownMenuSeparator />
                              <DropdownMenuItem
                                onSelect={() =>
                                  projectsStore.togglePinProject(proj.key, proj.node_ip, proj.cwd)
                                }
                              >
                                {proj.pinned ? (
                                  <PinOff className="size-3.5" />
                                ) : (
                                  <Pin className="size-3.5" />
                                )}
                                {proj.pinned ? '取消置顶项目' : '置顶项目'}
                              </DropdownMenuItem>
                              {proj.saved && proj.items.length === 0 && (
                                <DropdownMenuItem
                                  variant="destructive"
                                  onSelect={() => projectsStore.removeProject(proj.key)}
                                >
                                  <Trash2 className="size-3.5" /> 移除项目
                                </DropdownMenuItem>
                              )}
                            </DropdownMenuContent>
                          </DropdownMenu>
                        </div>
                      </div>

                      {!isCollapsed && (
                        <div className="flex flex-col gap-0.5">
                          {proj.items.length === 0 ? (
                            <div className="text-muted-foreground/50 flex items-center justify-between py-1 pr-2 pl-6 text-[11.5px]">
                              <span>暂无会话</span>
                              <button
                                type="button"
                                onClick={() => spawnProjectTerminal(proj)}
                                className="hover:text-foreground text-[11px] transition-colors"
                              >
                                + 终端
                              </button>
                            </div>
                          ) : (
                            proj.items.map((s) =>
                              renderSessionRow(s, {
                                scopeId: proj.key,
                                showProjectMeta: false,
                                showNodeMeta: false,
                                indent: true,
                              }),
                            )
                          )}
                        </div>
                      )}
                    </div>
                  )
                })
              )
            ) : nodeGroups.length === 0 ? (
              <div className="text-muted-foreground px-3 py-6 text-center text-xs">没有匹配的会话</div>
            ) : (
              nodeGroups.map((group) => {
                const cKey = `node:${group.ip}`
                const isCollapsed = !!projState.collapsed[cKey] && !filter.trim()
                const health = nodeHealthInfo(sysinfo[group.ip])
                const healthColor = health ? ['var(--ok)', 'var(--warn)', 'var(--bad)'][health.level] : undefined

                return (
                  <div key={group.ip} className="flex flex-col gap-0.5">
                    <button
                      type="button"
                      onClick={() => {
                        setOpenMenuKey(null)
                        projectsStore.toggleCollapse(cKey)
                      }}
                      className="text-muted-foreground/80 hover:text-foreground flex h-6.5 w-full items-center gap-1.5 rounded-md px-2 text-[11.5px] font-medium tracking-wide transition-colors"
                    >
                      <ChevronRight
                        className={cn(
                          'size-3 shrink-0 opacity-70 transition-transform duration-150',
                          !isCollapsed && 'rotate-90',
                        )}
                      />
                      <span
                        className="size-1.5 shrink-0 rounded-full"
                        style={{ background: group.color }}
                        aria-hidden
                      />
                      <span className="min-w-0 truncate text-left">{group.label}</span>
                      <span className="ml-auto flex shrink-0 items-center gap-1.5">
                        {health && health.level > 0 && (
                          <span
                            title={health.title}
                            className="size-1.5 rounded-full"
                            style={{ background: healthColor }}
                            aria-label={health.title}
                          />
                        )}
                        <span className="text-muted-foreground/55 font-mono text-[11px] tabular-nums">
                          {group.items.length}
                        </span>
                      </span>
                    </button>

                    {!isCollapsed && (
                      <div className="flex flex-col gap-0.5">
                        {group.items.map((s) =>
                          renderSessionRow(s, {
                            scopeId: cKey,
                            showProjectMeta: true,
                            showNodeMeta: false,
                          }),
                        )}
                      </div>
                    )}
                  </div>
                )
              })
            )}
          </div>
        )}
      </div>

      {/* Streamlined single-row Antigravity-style bottom utility bar */}
      <div className="safe-bottom text-muted-foreground flex shrink-0 items-center gap-1 px-2 pt-1.5">
        <SettingsMenu placement="footer" />
        {onOpenShortcuts && (
          <Hint label="快捷键说明 (⌘/)" side="top">
            <button
              type="button"
              onClick={() => {
                if (mobile) onAfterSelect?.()
                onOpenShortcuts()
              }}
              aria-label="快捷键说明"
              className="text-muted-foreground hover:bg-[var(--worktree-sidebar-accent)] hover:text-foreground flex size-8 shrink-0 items-center justify-center rounded-lg transition-colors"
            >
              <Keyboard className="size-4" />
            </button>
          </Hint>
        )}
        <Hint label="添加机器" side="top">
          <button
            type="button"
            onClick={() => setUi({ addMachine: true })}
            aria-label="添加机器"
            className="text-muted-foreground hover:bg-[var(--worktree-sidebar-accent)] hover:text-foreground flex size-8 shrink-0 items-center justify-center rounded-lg transition-colors"
          >
            <Server className="size-3.5" />
          </button>
        </Hint>
        <Hint label={healthHint} side="top">
          <button
            type="button"
            onClick={() => setUi({ system: true })}
            aria-label={healthHint}
            className="text-muted-foreground hover:bg-[var(--worktree-sidebar-accent)] hover:text-foreground ml-auto inline-flex h-8 shrink-0 items-center gap-1.5 rounded-lg px-2 font-mono text-xs tabular-nums transition-colors"
          >
            <span className={cn('size-2 shrink-0 rounded-full', healthDotCls)} aria-hidden />
            <span>{versionLabel}</span>
          </button>
        </Hint>
      </div>

      {/* Right-edge smooth 5px drag resizer (desktop only) */}
      {!mobile && (
        <div
          role="separator"
          aria-orientation="vertical"
          aria-label="调整左侧栏宽度"
          data-dragging={draggingResize ? 'true' : undefined}
          onPointerDown={(e) => {
            e.preventDefault()
            startXRef.current = e.clientX
            startWRef.current = pane.leftWidth
            setDraggingResize(true)
          }}
          onDoubleClick={() => paneStore.setLeftWidth(264)}
          title="拖拽调整宽度 · 双击还原"
          className="shell-sidebar-resizer -right-[2px]"
        />
      )}

      <AddProjectDialog open={addProjOpen} onOpenChange={setAddProjOpen} roster={roster} />

      {/* Kill confirmation modal */}
      <Dialog open={!!killTarget} onOpenChange={(v) => !v && !killing && setKillTarget(null)}>
        <DialogContent className="sm:max-w-[400px]">
          <DialogHeader>
            <DialogTitle>结束会话「{killTarget?.displayName}」？</DialogTitle>
            <DialogDescription>
              {killTarget ? sessionStopConfirmText(killTarget.session.runtime) : ''}
            </DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <Button variant="outline" disabled={killing} onClick={() => setKillTarget(null)}>
              取消
            </Button>
            <Button variant="destructive" disabled={killing} onClick={confirmKill}>
              {killing ? '结束中…' : '结束会话'}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </aside>
  )
}
