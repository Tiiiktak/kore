import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import {
  ChevronRight,
  Columns2,
  FolderOpen,
  Import,
  Keyboard,
  MessageSquare,
  MoreHorizontal,
  PanelLeftClose,
  Pencil,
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
import { useRosterCtx } from '@/lib/roster-context'
import { effectiveState, markActed, useSeenVersion } from '@/lib/seen'
import type { Session } from '@/lib/types'
import { setUi } from '@/lib/ui'
import { cn } from '@/lib/utils'

const MIN_W = 220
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

function providerMicroLabel(provider?: string): { text: string; cls: string } {
  const p = (provider || 'shell').toLowerCase()
  if (p === 'claude') return { text: 'claude', cls: 'text-[var(--claude)]' }
  if (p === 'agy' || p === 'antigravity') return { text: 'agy', cls: 'text-[var(--brand)]' }
  if (p === 'codex') return { text: 'codex', cls: 'text-[var(--ok)]' }
  if (p === 'shell') return { text: 'shell', cls: 'text-muted-foreground/65' }
  return { text: p.slice(0, 8), cls: 'text-muted-foreground/75' }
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
  useSeenVersion()
  const { roster, loading, error, refreshing, refresh, fetchedAt } = useRosterCtx()
  const sysinfo = useSysinfo()
  const [filter, setFilter] = useState('')
  const [collapsed, setCollapsed] = useState<Record<string, boolean>>({})
  const [openMenuKey, setOpenMenuKey] = useState<string | null>(null)
  const [draggingResize, setDraggingResize] = useState(false)
  const [killTarget, setKillTarget] = useState<{ session: Session; displayName: string } | null>(null)
  const [killing, setKilling] = useState(false)
  const startXRef = useRef(0)
  const startWRef = useRef(pane.leftWidth)

  const prefix = roster?.prefix || 'kore-'
  const labels = roster?.labels || emptyLabels
  const nodes = useMemo(() => buildNodes(roster?.nodes || []), [roster])
  const sessions = useMemo(() => roster?.sessions ?? [], [roster?.sessions])
  const visible = paneStore.visibleSessionKeys()
  const activeTab = paneStore.activeTab()
  const activeSessionKey =
    activeTab && (activeTab.kind === 'chat' || activeTab.kind === 'terminal')
      ? `${activeTab.node_ip}/${activeTab.name}`
      : ''

  const grouped = useMemo(() => {
    const q = filter.trim().toLowerCase()
    const byNode = new Map<string, Session[]>()
    for (const s of sessions) {
      const displayName = sessName(s, labels, prefix)
      const nLabel = nodeName(s.node_ip, nodes, labels)
      if (q) {
        const hay = `${displayName} ${s.name} ${s.provider || ''} ${nLabel} ${s.node_ip}`.toLowerCase()
        if (!hay.includes(q)) continue
      }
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
  }, [sessions, filter, labels, prefix, nodes])

  const openSession = useCallback(
    (s: Session, opts?: { kind?: 'chat' | 'terminal'; split?: 'right' | 'down' }) => {
      const st = effectiveState(s, paneStore.visibleSessionKeys(), fetchedAt)
      if (st === 'waiting') {
        markActed(sessKey(s))
        refresh()
      }
      const displayName = sessName(s, labels, prefix)
      const nLabel = nodeName(s.node_ip, nodes, labels)
      const kind: 'chat' | 'terminal' | undefined =
        opts?.kind ??
        (s.runtime === 'structured'
          ? 'chat'
          : s.default_view === 'chat'
            ? 'chat'
            : s.default_view === 'terminal'
              ? 'terminal'
              : undefined)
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
          kind,
        },
        opts?.split ? { split: opts.split } : undefined,
      )
      onAfterSelect?.()
    },
    [fetchedAt, labels, nodes, onAfterSelect, prefix, refresh],
  )

  const openFilesForSession = useCallback(
    (s: Session) => {
      const nLabel = nodeName(s.node_ip, nodes, labels)
      const directCwd = s.live_cwd || (s.cwd?.startsWith('/') ? s.cwd : '')
      paneStore.setMainMode('workbench')
      if (directCwd) {
        paneStore.openFiles({ node_ip: s.node_ip, root: directCwd, path: directCwd, nodeName: nLabel })
        onAfterSelect?.()
        return
      }
      void kFsRoots(s.node_ip)
        .then((res) => {
          const first = res.ok && res.roots?.length ? res.roots[0].path : '/'
          paneStore.openFiles({ node_ip: s.node_ip, root: first, path: first, nodeName: nLabel })
        })
        .catch(() => {
          paneStore.openFiles({ node_ip: s.node_ip, root: '/', path: '/', nodeName: nLabel })
        })
      onAfterSelect?.()
    },
    [labels, nodes, onAfterSelect],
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

  return (
    <aside
      aria-label="会话列表"
      style={mobile ? undefined : { width: Math.max(MIN_W, Math.min(MAX_W, pane.leftWidth)) }}
      className={cn(
        'bg-[var(--worktree-sidebar)] border-[var(--worktree-sidebar-border)] relative flex shrink-0 flex-col border-r select-none',
        mobile ? 'h-full w-full' : 'h-full',
      )}
    >
      {/* Top header */}
      <div className="border-border/60 flex h-[var(--chrome-header-h)] shrink-0 items-center gap-2 border-b px-3">
        <BrandMark animate="hover" className="size-4.5 shrink-0 text-[var(--claude)]" />
        <div
          role="group"
          aria-label="视图模式"
          className="bg-muted/80 flex shrink-0 items-center gap-0.5 rounded-lg p-0.5"
        >
          <button
            type="button"
            onClick={() => {
              paneStore.setMainMode('workbench')
              if (mobile) onAfterSelect?.()
            }}
            aria-pressed={pane.mainMode === 'workbench'}
            className={cn(
              'flex h-7 items-center rounded-md border px-2 text-[13px] font-medium transition-colors',
              pane.mainMode === 'workbench'
                ? 'bg-[var(--segment-active)] border-[var(--segment-active-border)] text-foreground shadow-2xs'
                : 'border-transparent text-muted-foreground hover:text-foreground',
            )}
          >
            工作台
          </button>
          <button
            type="button"
            onClick={() => {
              paneStore.setMainMode('overview')
              if (mobile) onAfterSelect?.()
            }}
            aria-pressed={pane.mainMode === 'overview'}
            className={cn(
              'relative flex h-7 items-center gap-1.5 rounded-md border px-2 text-[13px] font-medium transition-colors',
              pane.mainMode === 'overview'
                ? 'bg-[var(--segment-active)] border-[var(--segment-active-border)] text-foreground shadow-2xs'
                : 'border-transparent text-muted-foreground hover:text-foreground',
            )}
          >
            <span>总览</span>
            {(needsYou || doneSomewhere) && (
              <span
                className={cn('size-2 shrink-0 rounded-full', needsYou && 'kore-blink')}
                style={{ background: needsYou ? 'var(--st-waiting)' : 'var(--st-done)' }}
                aria-label={needsYou ? '有会话需要你回复' : '有会话刚完成'}
              />
            )}
          </button>
        </div>
        <div className="ml-auto flex shrink-0 items-center gap-0.5">
          <Hint label="新建会话" side="bottom">
            <button
              type="button"
              onClick={() => setUi({ newSession: true })}
              aria-label="新建会话"
              className="text-muted-foreground hover:bg-[var(--worktree-sidebar-accent)] hover:text-foreground flex size-7 items-center justify-center rounded-lg transition-colors"
            >
              <Plus className="size-4" />
            </button>
          </Hint>
          <Hint label="接管已有 tmux 会话" side="bottom">
            <button
              type="button"
              onClick={() => setUi({ adopt: true })}
              aria-label="接管已有 tmux 会话"
              className="text-muted-foreground hover:bg-[var(--worktree-sidebar-accent)] hover:text-foreground flex size-7 items-center justify-center rounded-lg transition-colors"
            >
              <Import className="size-4" />
            </button>
          </Hint>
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

      {/* Search & quick command bar */}
      <div className="shrink-0 px-2.5 pt-2.5 pb-2">
        <div className="bg-background/75 border-[var(--worktree-sidebar-border)] focus-within:border-ring relative flex h-9 items-center gap-2 rounded-lg border px-2.5 transition-colors">
          <Search className="text-muted-foreground/75 size-4 shrink-0" />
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
            placeholder="筛选会话、机器…"
            aria-label="筛选会话"
            className="text-foreground placeholder:text-muted-foreground/75 min-w-0 flex-1 bg-transparent text-[13.5px] outline-none"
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
              className="bg-muted/80 border-border/80 text-muted-foreground hover:bg-[var(--worktree-sidebar-accent)] hover:text-foreground inline-flex h-5.5 shrink-0 items-center rounded border px-1.5 font-mono text-[11px] leading-none transition-colors"
            >
              ⌘K
            </button>
          </Hint>
        </div>
      </div>

      {/* Machine-grouped live sessions */}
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
        ) : totalSessions === 0 ? (
          <div className="flex flex-col items-center gap-2 px-3 py-8 text-center">
            <div className="text-muted-foreground text-xs">暂无运行中的会话</div>
            <div className="flex items-center gap-1.5">
              <Button size="sm" className="h-7 text-xs" onClick={() => setUi({ newSession: true })}>
                <Plus className="size-3.5" />
                新建
              </Button>
              <Button size="sm" variant="outline" className="h-7 text-xs" onClick={() => setUi({ adopt: true })}>
                接管
              </Button>
            </div>
          </div>
        ) : grouped.length === 0 ? (
          <div className="text-muted-foreground px-3 py-6 text-center text-xs">没有匹配的会话</div>
        ) : (
          <div className="flex flex-col gap-3">
            {grouped.map((group) => {
              const isCollapsed = !!collapsed[group.ip] && !filter.trim()
              const health = nodeHealthInfo(sysinfo[group.ip])
              const healthColor = health ? ['var(--ok)', 'var(--warn)', 'var(--bad)'][health.level] : undefined

              return (
                <div key={group.ip} className="flex flex-col gap-0.5">
                  <button
                    type="button"
                    onClick={() => {
                      setOpenMenuKey(null)
                      setCollapsed((prev) => ({ ...prev, [group.ip]: !prev[group.ip] }))
                    }}
                    className="text-muted-foreground hover:text-foreground flex h-7 w-full items-center gap-1.5 rounded-md px-2 text-[12.5px] font-medium transition-colors"
                  >
                    <ChevronRight
                      className={cn(
                        'size-3.5 shrink-0 transition-transform duration-150',
                        !isCollapsed && 'rotate-90',
                      )}
                    />
                    <span
                      className="size-2 shrink-0 rounded-full"
                      style={{ background: group.color }}
                      aria-hidden
                    />
                    <span className="min-w-0 truncate text-left">{group.label}</span>
                    {group.self && (
                      <span className="bg-foreground/[0.08] text-muted-foreground shrink-0 rounded px-1.5 py-0.5 text-[11px] leading-none">
                        self
                      </span>
                    )}
                    <span className="ml-auto flex shrink-0 items-center gap-1.5">
                      {health && (
                        <span
                          title={health.title}
                          className="size-2 rounded-full"
                          style={{ background: healthColor }}
                          aria-label={health.title}
                        />
                      )}
                      <span className="text-muted-foreground/75 text-xs tabular-nums">{group.items.length}</span>
                    </span>
                  </button>

                  {!isCollapsed && (
                    <div className="flex flex-col gap-0.5">
                      {group.items.map((s) => {
                        const key = sessKey(s)
                        const st = effectiveState(s, visible, fetchedAt)
                        const displayName = sessName(s, labels, prefix)
                        const isActive = pane.mainMode === 'workbench' && activeSessionKey === key
                        const isVisibleElsewhere = !isActive && visible.has(key)
                        const menuOpen = openMenuKey === key
                        const pMeta = providerMicroLabel(s.provider)
                        const preferredKind: 'chat' | 'terminal' =
                          s.runtime === 'structured'
                            ? 'chat'
                            : s.default_view === 'chat'
                              ? 'chat'
                              : 'terminal'

                        return (
                          <div
                            key={key}
                            role="button"
                            tabIndex={0}
                            draggable={!mobile}
                            onDragStart={(e) => {
                              const payload: SessionDragPayload = {
                                node_ip: s.node_ip,
                                name: s.name,
                                label: displayName,
                                node: group.label,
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
                            title={`${displayName} (${s.name}) · ${group.label} · 拖拽到面板边缘可分屏`}
                            data-menu-open={menuOpen ? 'true' : undefined}
                            className={cn(
                              'group relative flex min-h-[48px] cursor-pointer items-center gap-2.5 rounded-lg px-2.5 py-1.5 text-sm transition-colors',
                              isActive
                                ? 'bg-[var(--worktree-sidebar-accent)] text-foreground font-medium'
                                : menuOpen
                                  ? 'bg-[var(--worktree-sidebar-accent)]/70 text-foreground'
                                  : isVisibleElsewhere
                                    ? 'text-foreground/90 hover:bg-[var(--worktree-sidebar-accent)]/70'
                                    : 'text-foreground/80 hover:bg-[var(--worktree-sidebar-accent)]/70 hover:text-foreground',
                            )}
                          >
                            <StatusDot state={st} />
                            <div className="flex min-w-0 flex-1 flex-col gap-0.5">
                              <span className="truncate leading-5">{displayName}</span>
                              <span className="text-muted-foreground/80 truncate font-mono text-xs leading-4">
                                {s.name}
                                {s.live_cwd ? ` · ${s.live_cwd.split('/').filter(Boolean).pop() || ''}` : ''}
                              </span>
                            </div>

                            {/* Right-side micro provider label (fades out on hover/open without layout shift) */}
                            <span
                              data-menu-open={menuOpen ? 'true' : undefined}
                              className={cn(
                                'pointer-events-none shrink-0 font-mono text-xs tracking-tight opacity-85 transition-opacity duration-100 group-hover:opacity-0 group-focus-within:opacity-0 data-[menu-open=true]:opacity-0 touch:opacity-0',
                                pMeta.cls,
                              )}
                            >
                              {pMeta.text}
                            </span>

                            {/* Right-edge quick actions overlay (never display:none so Radix trigger anchor stays stable) */}
                            <div
                              data-menu-open={menuOpen ? 'true' : undefined}
                              className="pointer-events-none absolute inset-y-0 right-0 z-10 flex items-center gap-0.5 rounded-r-lg bg-gradient-to-l from-[var(--worktree-sidebar-accent)] via-[var(--worktree-sidebar-accent)]/95 to-transparent pl-4 pr-1.5 opacity-0 transition-opacity duration-100 group-hover:pointer-events-auto group-hover:opacity-100 group-focus-within:pointer-events-auto group-focus-within:opacity-100 data-[menu-open=true]:pointer-events-auto data-[menu-open=true]:opacity-100 touch:pointer-events-auto touch:opacity-100"
                              onClick={(e) => e.stopPropagation()}
                            >
                              {s.provider !== 'shell' && (
                                <button
                                  type="button"
                                  title="对话视图"
                                  aria-label="对话视图"
                                  onClick={() => openSession(s, { kind: 'chat' })}
                                  className="text-muted-foreground hover:bg-background/80 hover:text-foreground flex size-6 items-center justify-center rounded-md transition-colors"
                                >
                                  <MessageSquare className="size-3.5" />
                                </button>
                              )}
                              {s.runtime !== 'structured' && (
                                <button
                                  type="button"
                                  title="终端视图"
                                  aria-label="终端视图"
                                  onClick={() => openSession(s, { kind: 'terminal' })}
                                  className="text-muted-foreground hover:bg-background/80 hover:text-foreground flex size-6 items-center justify-center rounded-md transition-colors"
                                >
                                  <Terminal className="size-3.5" />
                                </button>
                              )}
                              <button
                                type="button"
                                title="右侧分屏打开"
                                aria-label="右侧分屏打开"
                                onClick={() => openSession(s, { split: 'right' })}
                                className="text-muted-foreground hover:bg-background/80 hover:text-foreground flex size-6 items-center justify-center rounded-md transition-colors"
                              >
                                <Columns2 className="size-3.5" />
                              </button>
                              <DropdownMenu
                                modal={false}
                                open={menuOpen}
                                onOpenChange={(v) =>
                                  setOpenMenuKey(v ? key : openMenuKey === key ? null : openMenuKey)
                                }
                              >
                                <DropdownMenuTrigger asChild>
                                  <button
                                    type="button"
                                    title="更多操作"
                                    aria-label="更多操作"
                                    className="text-muted-foreground hover:bg-background/80 hover:text-foreground data-[state=open]:bg-background/80 flex size-6 items-center justify-center rounded-md transition-colors"
                                  >
                                    <MoreHorizontal className="size-4" />
                                  </button>
                                </DropdownMenuTrigger>
                                <DropdownMenuContent align="end" className="min-w-36">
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
                                    <Pencil /> 重命名
                                  </DropdownMenuItem>
                                  <DropdownMenuItem onSelect={() => openFilesForSession(s)}>
                                    <FolderOpen /> 浏览文件
                                  </DropdownMenuItem>
                                  <DropdownMenuSeparator />
                                  <DropdownMenuItem
                                    variant="destructive"
                                    onSelect={() => setKillTarget({ session: s, displayName })}
                                  >
                                    <Trash2 /> 结束会话
                                  </DropdownMenuItem>
                                </DropdownMenuContent>
                              </DropdownMenu>
                            </div>
                          </div>
                        )
                      })}
                    </div>
                  )}
                </div>
              )
            })}
          </div>
        )}
      </div>

      {/* Calm two-row bottom-left footer matching clean desktop workbench proportions */}
      <div className="border-border/60 text-muted-foreground flex shrink-0 flex-col gap-1.5 border-t px-2.5 pt-2 pb-2.5">
        <div className="flex items-center gap-1">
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
                className="text-muted-foreground hover:bg-[var(--worktree-sidebar-accent)] hover:text-foreground flex size-9 shrink-0 items-center justify-center rounded-lg transition-colors"
              >
                <Keyboard className="size-4" />
              </button>
            </Hint>
          )}
        </div>
        <div className="border-border/80 bg-card/70 flex h-9 items-center overflow-hidden rounded-lg border">
          <Hint label={healthHint} side="top">
            <button
              type="button"
              onClick={() => setUi({ system: true })}
              aria-label={healthHint}
              className="text-foreground/85 hover:bg-[var(--worktree-sidebar-accent)]/70 hover:text-foreground inline-flex h-full min-w-0 flex-1 items-center gap-2 px-3 text-[13px] font-medium tabular-nums transition-colors"
            >
              <span className={cn('size-2 shrink-0 rounded-full', healthDotCls)} aria-hidden />
              <span className="truncate">{versionLabel}</span>
            </button>
          </Hint>
          <div className="bg-border/70 h-4 w-px shrink-0" />
          <button
            type="button"
            onClick={() => setUi({ addMachine: true })}
            className="text-muted-foreground hover:bg-[var(--worktree-sidebar-accent)]/70 hover:text-foreground inline-flex h-full shrink-0 items-center gap-1.5 px-3 text-[13px] transition-colors"
          >
            <Server className="size-3.5" />
            <span>添加机器</span>
          </button>
        </div>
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
          className="shell-sidebar-resizer -right-[2px]"
        />
      )}

      {/* Kill session confirmation dialog */}
      <Dialog open={!!killTarget} onOpenChange={(v) => !v && !killing && setKillTarget(null)}>
        <DialogContent className="sm:max-w-[400px]">
          <DialogHeader>
            <DialogTitle>结束 {killTarget?.displayName}？</DialogTitle>
            <DialogDescription>
              {sessionStopConfirmText(killTarget?.session.runtime)}
            </DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <Button variant="outline" onClick={() => setKillTarget(null)} disabled={killing}>
              取消
            </Button>
            <Button variant="destructive" onClick={() => void confirmKill()} disabled={killing}>
              {killing ? '结束中…' : '结束会话'}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </aside>
  )
}
