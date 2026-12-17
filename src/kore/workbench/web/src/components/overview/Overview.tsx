import { useEffect, useMemo, useRef, useState } from 'react'
import {
  ChevronDown,
  ChevronRight,
  CircleFadingArrowUp,
  Ellipsis,
  Folder,
  Import,
  LayoutGrid,
  Loader2,
  Pencil,
  Plus,
  RefreshCw,
  RotateCw,
  Search,
  Server,
  Star,
  Terminal,
  TerminalSquare,
  Trash2,
  X,
} from 'lucide-react'
import { toast } from 'sonner'
import { kNode, type NodeMetrics } from '@/lib/api'
import { useQuickTerminal } from '@/hooks/useQuickTerminal'
import { useSysinfo } from '@/hooks/useSysinfo'
import { useIsMobile } from '@/hooks/useIsMobile'
import { BrandMark } from '@/components/BrandMark'
import { NewTabPopover } from '@/components/pane/NewTabPopover'
import { Segmented } from '@/components/Segmented'
import { SettingsMenu } from '@/components/SettingsMenu'
import { ProgramIcon } from '@/components/shell/ProgramIcon'
import { isSignalState, STATE_TAG, StatusDot } from '@/components/StatusDot'
import { Button } from '@/components/ui/button'
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover'
import { ConfirmPopover } from '@/components/ConfirmPopover'
import { Hint } from '@/components/Hint'
import { useRosterCtx } from '@/lib/roster-context'
import { useActivityStore } from '@/lib/activity'
import { useStars } from '@/hooks/useStars'
import { effectiveState, markActed, useSeenVersion } from '@/lib/seen'
import { isTerminalOnlyProvider } from '@/lib/runtime/client-runtime'
import { paneStore, usePaneVersion } from '@/lib/pane/store'
import { projectBaseName } from '@/lib/projects'
import {
  activityToSignal,
  computeNodeHealth,
  killSession,
  type NodeHealthItem,
} from '@/lib/session-actions'
import { setUi } from '@/lib/ui'
import { useAutoTitleMode } from '@/lib/term/settings'
import {
  STATE_LABEL,
  buildNodes,
  effectiveSessionCwd,
  effectiveSessionProgram,
  effectiveSessionProvider,
  emptyLabels,
  nodeName,
  nodeOrder,
  sessKey,
  sessionDisplayTitle,
  sessionLiveStatusLabel,
  sessionStopConfirmText,
  versionLt,
  type NodeView,
} from '@/lib/kore'
import type { Labels, Session } from '@/lib/types'
import { cn } from '@/lib/utils'

function fmtRelativeAge(sinceSec?: number): string {
  if (!sinceSec) return ''
  const delta = Math.max(0, Math.floor(Date.now() / 1000 - sinceSec))
  if (delta < 60) return 'now'
  if (delta < 3600) return `${Math.floor(delta / 60)}m`
  if (delta < 86400) return `${Math.floor(delta / 3600)}h`
  return `${Math.floor(delta / 86400)}d`
}

function MobileStatusIndicator({
  state,
  provider,
  since,
}: {
  state: string
  provider?: string
  since?: number
}) {
  if (state === 'busy') {
    return (
      <span
        className="relative inline-block size-2.5 shrink-0 rounded-full bg-[var(--st-busy)] text-[var(--st-busy)] kore-pulse"
        aria-label="运行中"
      />
    )
  }
  if (state === 'waiting') {
    return (
      <span
        className="inline-block size-2.5 shrink-0 rounded-full bg-[var(--st-waiting)] shadow-[0_0_8px_rgba(227,179,65,0.65)] kore-blink"
        aria-label="需要你"
      />
    )
  }
  if (state === 'done') {
    return (
      <span
        className="inline-block size-2.5 shrink-0 rounded-full bg-[var(--st-done)] ring-4 ring-[var(--st-done)]/20"
        aria-label="刚完成"
      />
    )
  }
  if (state === 'error' || state === 'dead') {
    return (
      <span
        className="inline-block size-2.5 shrink-0 rounded-full bg-[var(--st-dead)]"
        aria-label={state === 'error' ? '异常' : '已断开'}
      />
    )
  }
  if (state === 'dormant') {
    return (
      <span
        className="inline-block size-2.5 shrink-0 rounded-full border-2 border-[var(--st-dormant)] bg-transparent"
        aria-label="休眠 · 待唤醒"
      />
    )
  }
  if (isTerminalOnlyProvider(provider)) {
    return <Terminal className="size-3.5 shrink-0 text-muted-foreground/75" aria-label="终端" />
  }
  const age = fmtRelativeAge(since)
  return age ? (
    <span className="shrink-0 font-mono text-[12.5px] tabular-nums text-muted-foreground/75">
      {age}
    </span>
  ) : null
}

function openHostManager(tab: 'hosts' | 'adopt' | 'tunnels' | 'ports' = 'hosts') {
  window.dispatchEvent(new CustomEvent('kore:open-host-manager', { detail: { tab } }))
}

function overviewStateRank(st?: string): number {
  switch (st) {
    case 'waiting':
      return 0
    case 'error':
      return 1
    case 'dead':
      return 2
    case 'busy':
      return 3
    case 'done':
      return 4
    case 'dormant':
      return 5
    default:
      return 6
  }
}

export interface OpenPayload {
  session: Session
  labels: Labels
  prefix: string
  nodes: Record<string, NodeView>
}

// The KPI tiles double as the state filter. '' = all states.
type StFilter = '' | 'waiting' | 'busy' | 'done' | 'error' | 'dead' | 'dormant'
const ST_TILES: Array<{ st: Exclude<StFilter, ''>; label: string; tone: string; optional?: boolean }> = [
  { st: 'waiting', label: STATE_LABEL.waiting, tone: 'text-st-waiting' },
  { st: 'busy', label: STATE_LABEL.busy, tone: 'text-st-busy' },
  { st: 'done', label: STATE_LABEL.done, tone: 'text-st-done' },
  { st: 'dormant', label: STATE_LABEL.dormant, tone: 'text-st-dormant', optional: true },
  { st: 'error', label: STATE_LABEL.error, tone: 'text-st-dead', optional: true },
  { st: 'dead', label: STATE_LABEL.dead, tone: 'text-st-dead', optional: true },
]

export function Overview({
  onOpen,
  onSwitchToProjects,
}: {
  onOpen: (p: OpenPayload) => void
  onSwitchToProjects?: () => void
}) {
  const { roster, loading, error, refreshing, refresh, fetchedAt } = useRosterCtx()
  const act = useActivityStore()
  const sysinfo = useSysinfo()
  const quickTerm = useQuickTerminal()
  const mobile = useIsMobile()
  const { stars, toggle } = useStars()
  useSeenVersion()
  usePaneVersion()
  useAutoTitleMode()
  const visible = paneStore.visibleSessionKeys()
  const [filter, setFilter] = useState('') // '' = all machines, else node_ip
  const [stFilter, setStFilter] = useState<StFilter>('')
  const [mobileSearchOpen, setMobileSearchOpen] = useState(false)
  const [mobileQuery, setMobileQuery] = useState('')
  const [pinnedOpen, setPinnedOpen] = useState(true)
  const [projectsOpen, setProjectsOpen] = useState(true)
  const [collapsedNodes, setCollapsedNodes] = useState<Record<string, boolean>>({})

  const prefix = roster?.prefix || 'kore-'
  const labels = roster?.labels || emptyLabels
  const nodes = useMemo<Record<string, NodeView>>(() => buildNodes(roster?.nodes || []), [roster])
  const all = useMemo(() => (roster?.sessions || []).filter((s) => !s.ephemeral), [roster])
  // Merge roster effectiveState with live OSC 7501 activityStore state so Overview KPIs & cards
  // always stay in lockstep with the sidebar Activity badge and ActivityModeDrawer.
  const shownState = (s: Session) => {
    const base = effectiveState(s, visible, fetchedAt)
    const rec = act.bySession[sessKey(s)]?.[0]
    const live = activityToSignal(rec?.state, { errorAs: 'error' })
    if (!live) return base
    return overviewStateRank(live) < overviewStateRank(base) ? live : base
  }
  const enrichedSession = (s: Session): { session: Session; activityApp?: string } => {
    const rec = act.bySession[sessKey(s)]?.[0]
    if (!rec) return { session: s }
    if (s.summary && s.summary.trim()) return { session: s, activityApp: rec.app }
    const parts: string[] = []
    if (typeof rec.progress === 'number') parts.push(`${Math.round(rec.progress)}%`)
    if (rec.title) parts.push(rec.title)
    if (rec.msg) parts.push(rec.msg)
    const liveSummary = parts.join(' · ')
    return { session: liveSummary ? { ...s, summary: liveSummary } : s, activityApp: rec.app }
  }

  // star-pinned stable sort, then group by node in node order
  const rows = useMemo(() => {
    const out = all.slice()
    out.sort((a, b) => {
      const sa = stars.has(sessKey(a)) ? 0 : 1
      const sb = stars.has(sessKey(b)) ? 0 : 1
      if (sa !== sb) return sa - sb
      const na = nodeOrder(a.node_ip, nodes)
      const nb = nodeOrder(b.node_ip, nodes)
      return na < nb ? -1 : na > nb ? 1 : 0
    })
    return out.filter((s) => (!filter || s.node_ip === filter) && (!stFilter || shownState(s) === stFilter))
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [roster, stars, nodes, filter, stFilter, fetchedAt, visible.size, act.version])

  const counts: Record<string, number> = {}
  for (const s of all) counts[s.node_ip] = (counts[s.node_ip] || 0) + 1
  const stateCounts: Record<string, number> = {}
  for (const s of all) {
    const st = shownState(s)
    stateCounts[st] = (stateCounts[st] || 0) + 1
  }

  const nodeIps = useMemo(
    () => Object.keys(nodes).sort((a, b) => (nodeOrder(a, nodes) < nodeOrder(b, nodes) ? -1 : 1)),
    [nodes],
  )

  const openSession = (s: Session) => {
    // "进去处理" a waiting session: stop its blink now, and force a fresh rescan so the real
    // state (busy/idle once you've answered, or still waiting if the prompt's up) lands fast
    // instead of waiting out the 10s cached poll.
    if (shownState(s) === 'waiting') {
      markActed(sessKey(s))
      refresh()
    }
    onOpen({ session: s, labels, prefix, nodes })
  }

  // group consecutive rows by node for section headers
  const groups: Array<{ ip: string; rows: Session[] }> = []
  for (const s of rows) {
    const last = groups[groups.length - 1]
    if (last && last.ip === s.node_ip) last.rows.push(s)
    else groups.push({ ip: s.node_ip, rows: [s] })
  }

  const filtered = !!(filter || stFilter)
  const clearFilters = () => {
    setFilter('')
    setStFilter('')
  }

  // ---- Antigravity-inspired Mobile Overview (frameless, airy, host-pill top bar) ----
  if (mobile) {
    const q = mobileQuery.trim().toLowerCase()
    const matchQuery = (s: Session) => {
      if (!q) return true
      const name = sessionDisplayTitle(s, labels.sessions[sessKey(s)]?.name)
      const nLabel = nodeName(s.node_ip, nodes, labels)
      const hay = `${name} ${s.name} ${effectiveSessionCwd(s)} ${effectiveSessionProvider(s)} ${s.fg_process || ''} ${s.first_prompt || ''} ${nLabel}`.toLowerCase()
      return hay.includes(q)
    }
    const mobileRows = rows.filter(matchQuery)
    const pinnedRows = mobileRows.filter((s) => stars.has(sessKey(s)))
    const mobileGroups: Array<{ ip: string; rows: Session[] }> = []
    for (const s of mobileRows) {
      const last = mobileGroups[mobileGroups.length - 1]
      if (last && last.ip === s.node_ip) last.rows.push(s)
      else mobileGroups.push({ ip: s.node_ip, rows: [s] })
    }
    const activeHostLabel = filter ? nodeName(filter, nodes, labels) : '所有机器'
    const hasDegraded = Boolean(
      error || roster?.stale || (roster?.unreachable_nodes && roster.unreachable_nodes.length > 0),
    )

    return (
      <div className="bg-[var(--app-canvas)] flex h-full w-full flex-col overflow-hidden">
        {/* Unified mobile header: [Brand] [项目 | 总览] ... [Search] [Settings] [Refresh] [+] */}
        <header className="safe-top border-border/40 bg-[var(--app-canvas)] flex min-h-[52px] shrink-0 items-center gap-2 border-b px-3.5 select-none">
          <BrandMark className="size-5 shrink-0 text-[var(--claude)]" />

          {onSwitchToProjects ? (
            <Segmented<'projects' | 'overview'>
              size="sm"
              ariaLabel="切换首页视图"
              value="overview"
              onChange={(v) => {
                if (v === 'projects') onSwitchToProjects()
              }}
              options={[
                {
                  value: 'projects',
                  label: (
                    <span className="inline-flex items-center gap-1">
                      <Folder className="size-3.5" />
                      <span>项目</span>
                    </span>
                  ),
                },
                {
                  value: 'overview',
                  label: (
                    <span className="inline-flex items-center gap-1">
                      <LayoutGrid className="size-3.5" />
                      <span>总览</span>
                    </span>
                  ),
                },
              ]}
            />
          ) : (
            <span className="text-[14px] font-semibold tracking-tight">总览</span>
          )}

          <div className="ml-auto flex items-center gap-0.5">
            <button
              type="button"
              onClick={() => {
                setMobileSearchOpen((v) => !v)
                if (mobileSearchOpen) setMobileQuery('')
              }}
              aria-label="搜索会话"
              className={cn(
                'flex size-9 items-center justify-center rounded-xl transition-colors',
                mobileSearchOpen
                  ? 'bg-accent text-foreground'
                  : 'text-muted-foreground hover:bg-accent hover:text-foreground',
              )}
            >
              <Search className="size-[18px]" strokeWidth={1.85} />
            </button>
            <SettingsMenu placement="topbar" />
            <button
              type="button"
              onClick={refresh}
              disabled={refreshing}
              aria-label="刷新"
              className="text-muted-foreground hover:bg-accent hover:text-foreground flex size-9 items-center justify-center rounded-xl transition-colors disabled:opacity-50"
            >
              <RefreshCw className={cn('size-[18px]', refreshing && 'animate-spin')} strokeWidth={1.85} />
            </button>
            <NewTabPopover
              asNewWorkspace
              align="end"
              initialNodeIp={filter || undefined}
              trigger={
                <button
                  type="button"
                  aria-label="新建终端或会话"
                  className="text-muted-foreground hover:bg-accent hover:text-foreground flex size-9 items-center justify-center rounded-xl transition-colors"
                >
                  <Plus className="size-[18px]" strokeWidth={1.85} />
                </button>
              }
            />
          </div>
        </header>

        {/* Expandable frameless mobile search bar (16px font — never triggers iOS zoom) */}
        {mobileSearchOpen && (
          <div className="border-border/40 border-b px-4 py-2">
            <div className="bg-foreground/[0.05] flex h-10 items-center gap-2 rounded-xl px-3">
              <Search className="size-4 shrink-0 text-muted-foreground/70" />
              <input
                value={mobileQuery}
                onChange={(e) => setMobileQuery(e.target.value)}
                placeholder="搜索会话、目录、机器…"
                autoFocus
                className="min-w-0 flex-1 bg-transparent text-[16px] text-foreground placeholder:text-muted-foreground/65 outline-none"
              />
              {mobileQuery && (
                <button
                  type="button"
                  onClick={() => setMobileQuery('')}
                  aria-label="清空搜索"
                  className="text-muted-foreground flex size-6 items-center justify-center rounded-full"
                >
                  <X className="size-4" />
                </button>
              )}
            </div>
          </div>
        )}

        {/* Airy Antigravity-style scrollable conversation list */}
        <div className="scrollbar-sleek safe-bottom min-h-0 flex-1 overflow-y-auto px-4 pt-3 pb-8">
          {/* Compact host selector + state filter pills */}
          <div className="mb-3 flex items-center gap-1.5 overflow-x-auto [scrollbar-width:none]">
            <DropdownMenu>
              <DropdownMenuTrigger asChild>
                <button
                  type="button"
                  aria-label="切换机器筛选"
                  className="border-border/75 bg-card/85 hover:bg-accent/70 flex h-7 max-w-[148px] shrink-0 items-center gap-1.5 rounded-full border px-2.5 text-xs font-medium text-foreground transition-colors"
                >
                  <Server className="size-3 shrink-0 text-muted-foreground" />
                  <span
                    className={cn(
                      'size-1.5 shrink-0 rounded-full',
                      hasDegraded ? 'bg-[var(--warn)]' : 'bg-[var(--ok)]',
                    )}
                    aria-hidden
                  />
                  <span className="min-w-0 truncate">{activeHostLabel}</span>
                  <ChevronDown className="size-3 shrink-0 text-muted-foreground" />
                </button>
              </DropdownMenuTrigger>
              <DropdownMenuContent align="start" className="w-56">
                <DropdownMenuItem
                  onSelect={() => setFilter('')}
                  className={cn(!filter && 'bg-accent font-medium')}
                >
                  <span className="size-2 rounded-full bg-[var(--ok)]" />
                  <span className="flex-1">所有机器</span>
                  <span className="font-mono text-xs text-muted-foreground tabular-nums">{all.length}</span>
                </DropdownMenuItem>
                {nodeIps.map((ip) => (
                  <DropdownMenuItem
                    key={ip}
                    onSelect={() => setFilter(ip)}
                    className={cn(filter === ip && 'bg-accent font-medium')}
                  >
                    <span
                      className="size-2 rounded-full"
                      style={{ background: nodes[ip]?.color || 'var(--muted-foreground)' }}
                    />
                    <span className="min-w-0 flex-1 truncate">{nodeName(ip, nodes, labels)}</span>
                    <span className="font-mono text-xs text-muted-foreground tabular-nums">
                      {counts[ip] || 0}
                    </span>
                  </DropdownMenuItem>
                ))}
                <DropdownMenuSeparator />
                <DropdownMenuItem onSelect={() => openHostManager('hosts')}>
                  <Server className="size-3.5" />
                  <span>添加 / 管理机器…</span>
                </DropdownMenuItem>
              </DropdownMenuContent>
            </DropdownMenu>

            {(stateCounts.waiting > 0 || stateCounts.busy > 0 || stateCounts.done > 0 || stateCounts.dormant > 0 || stateCounts.error > 0 || stateCounts.dead > 0 || stFilter) && (
              <>
                <button
                  type="button"
                  onClick={() => setStFilter('')}
                  className={cn(
                    'shrink-0 rounded-full px-2.5 py-1 text-xs font-medium transition-colors',
                    !stFilter
                      ? 'bg-foreground text-background'
                      : 'bg-foreground/[0.06] text-muted-foreground',
                  )}
                >
                  全部 {all.length}
                </button>
                {ST_TILES.map((t) => {
                  const cnt = stateCounts[t.st] || 0
                  if (cnt === 0 && stFilter !== t.st) return null
                  return (
                    <button
                      key={t.st}
                      type="button"
                      onClick={() => setStFilter(stFilter === t.st ? '' : t.st)}
                      className={cn(
                        'shrink-0 rounded-full px-2.5 py-1 text-xs font-medium transition-colors',
                        stFilter === t.st
                          ? 'bg-foreground text-background'
                          : 'bg-foreground/[0.06] text-muted-foreground',
                      )}
                    >
                      {t.label} {cnt}
                    </button>
                  )
                })}
              </>
            )}
          </div>

          {error && (
            <div className="text-bad bg-bad-bg mb-3 rounded-xl px-3.5 py-2.5 text-xs">{error}</div>
          )}

          {/* Pinned Conversations section (Antigravity ref top section) */}
          {pinnedRows.length > 0 && (
            <section className="mb-5">
              <button
                type="button"
                onClick={() => setPinnedOpen((v) => !v)}
                className="mb-1.5 flex items-center gap-1 text-[13px] font-medium text-muted-foreground"
              >
                <span>置顶会话</span>
                <ChevronDown
                  className={cn(
                    'size-3.5 transition-transform duration-150',
                    !pinnedOpen && '-rotate-90',
                  )}
                />
              </button>
              {pinnedOpen && (
                <div className="flex flex-col">
                  {pinnedRows.map((s) => {
                    const key = sessKey(s)
                    const st = shownState(s)
                    const rec = act.bySession[key]?.[0]
                    const title = sessionDisplayTitle(s, labels.sessions[key]?.name)
                    const cwd = effectiveSessionCwd(s)
                    const cwdBase = projectBaseName(cwd)
                    const liveStatus = sessionLiveStatusLabel(s, st)
                    const prog = effectiveSessionProgram(s, rec?.app)
                    const subtitleParts = [liveStatus, cwdBase !== '~' ? cwdBase : nodeName(s.node_ip, nodes, labels)].filter(Boolean)
                    return (
                      <div
                        key={`pin:${key}`}
                        role="button"
                        tabIndex={0}
                        onClick={() => openSession(s)}
                        onKeyDown={(e) => {
                          if (e.key === 'Enter' || e.key === ' ') {
                            e.preventDefault()
                            openSession(s)
                          }
                        }}
                        className="active:bg-foreground/[0.06] -mx-2 flex items-center gap-3 rounded-xl px-2.5 py-2.5 transition-colors"
                      >
                        <ProgramIcon program={prog} size="md" />
                        <div className="min-w-0 flex-1">
                          <div className="truncate text-[15.5px] font-medium leading-snug text-foreground">
                            {title}
                          </div>
                          <div className="mt-0.5 flex items-center gap-1.5 text-[12.5px] text-muted-foreground/80">
                            <span className="truncate">{subtitleParts.join(' · ')}</span>
                          </div>
                          {s.first_prompt && s.first_prompt !== title && (
                            <div className="mt-0.5 truncate text-[12px] text-muted-foreground/65">
                              {s.first_prompt}
                            </div>
                          )}
                        </div>
                        <div className="flex shrink-0 items-center gap-3">
                          <MobileStatusIndicator
                            state={st}
                            provider={effectiveSessionProvider(s)}
                            since={s.state_since}
                          />
                        </div>
                      </div>
                    )
                  })}
                </div>
              )}
            </section>
          )}

          {/* Machine-grouped sessions (Antigravity Projects section) */}
          <section>
            <div className="mb-2 flex items-center justify-between">
              <button
                type="button"
                onClick={() => setProjectsOpen((v) => !v)}
                className="flex items-center gap-1 text-[13px] font-medium text-muted-foreground"
              >
                <span>全部机器</span>
                <ChevronDown
                  className={cn(
                    'size-3.5 transition-transform duration-150',
                    !projectsOpen && '-rotate-90',
                  )}
                />
              </button>
              <div className="flex items-center gap-1">
                <button
                  type="button"
                  onClick={() => openHostManager('adopt')}
                  aria-label="接管已有 tmux 会话"
                  className="text-muted-foreground hover:text-foreground flex size-7 items-center justify-center rounded-lg"
                >
                  <Import className="size-4" />
                </button>
                <button
                  type="button"
                  onClick={() => openHostManager('hosts')}
                  aria-label="添加机器"
                  className="text-muted-foreground hover:text-foreground flex size-7 items-center justify-center rounded-lg"
                >
                  <Server className="size-4" />
                </button>
              </div>
            </div>

            {projectsOpen && (
              <div className="flex flex-col gap-4">
                {loading && !roster ? (
                  <div className="flex flex-col gap-3 py-2">
                    {Array.from({ length: 5 }, (_, i) => (
                      <div key={i} className="bg-muted/50 h-12 animate-pulse rounded-xl" />
                    ))}
                  </div>
                ) : mobileGroups.length === 0 ? (
                  filtered || q ? (
                    <NoMatch
                      onClear={() => {
                        clearFilters()
                        setMobileQuery('')
                      }}
                    />
                  ) : (
                    <EmptyState />
                  )
                ) : (
                  mobileGroups.map((g) => {
                    const isClosed = !!collapsedNodes[g.ip] && !q
                    const nLabel = nodeName(g.ip, nodes, labels)
                    return (
                      <div key={g.ip} className="flex flex-col">
                        <div className="flex items-center justify-between py-1">
                          <button
                            type="button"
                            onClick={() =>
                              setCollapsedNodes((prev) => ({ ...prev, [g.ip]: !prev[g.ip] }))
                            }
                            className="flex min-w-0 flex-1 items-center gap-2 text-left text-[14.5px] font-medium text-foreground/85"
                          >
                            <ChevronRight
                              className={cn(
                                'size-3.5 shrink-0 text-muted-foreground transition-transform duration-150',
                                !isClosed && 'rotate-90',
                              )}
                            />
                            <Server className="size-3.5 shrink-0 text-muted-foreground" />
                            <span className="truncate">{nLabel}</span>
                          </button>
                          <NewTabPopover
                            asNewWorkspace
                            align="end"
                            initialNodeIp={g.ip}
                            trigger={
                              <button
                                type="button"
                                aria-label={`在 ${nLabel} 新建终端`}
                                className="text-muted-foreground hover:text-foreground flex size-7 items-center justify-center rounded-lg"
                              >
                                <Plus className="size-4" />
                              </button>
                            }
                          />
                        </div>

                        {!isClosed && (
                          <div className="flex flex-col pl-5">
                            {g.rows.map((s) => {
                              const key = sessKey(s)
                              const st = shownState(s)
                              const rec = act.bySession[key]?.[0]
                              const title = sessionDisplayTitle(s, labels.sessions[key]?.name)
                              const isStarred = stars.has(key)
                              const cwd = effectiveSessionCwd(s)
                              const cwdBase = projectBaseName(cwd)
                              const liveStatus = sessionLiveStatusLabel(s, st)
                              const prog = effectiveSessionProgram(s, rec?.app)
                              const metaLine = [liveStatus, cwdBase && cwdBase !== title ? cwdBase : '']
                                .filter(Boolean)
                                .join(' · ')
                              return (
                                <div
                                  key={key}
                                  role="button"
                                  tabIndex={0}
                                  onClick={() => openSession(s)}
                                  onKeyDown={(e) => {
                                    if (e.key === 'Enter' || e.key === ' ') {
                                      e.preventDefault()
                                      openSession(s)
                                    }
                                  }}
                                  className="active:bg-foreground/[0.06] -mx-2 flex items-center gap-2.5 rounded-xl px-2.5 py-2.5 transition-colors"
                                >
                                  <ProgramIcon program={prog} size="md" />
                                  <div className="min-w-0 flex-1">
                                    <div className="truncate text-[15px] font-medium leading-snug text-foreground">
                                      {title}
                                    </div>
                                    {metaLine && (
                                      <div className="mt-0.5 truncate text-[12px] text-muted-foreground/75">
                                        {metaLine}
                                      </div>
                                    )}
                                    {s.first_prompt && s.first_prompt !== title && (
                                      <div className="mt-0.5 truncate text-[11.5px] text-muted-foreground/60">
                                        {s.first_prompt}
                                      </div>
                                    )}
                                  </div>
                                  <button
                                    type="button"
                                    aria-label={isStarred ? '取消置顶' : '置顶会话'}
                                    onClick={(e) => {
                                      e.stopPropagation()
                                      toggle(key)
                                    }}
                                    className={cn(
                                      'flex size-7 shrink-0 items-center justify-center rounded-lg transition-colors',
                                      isStarred
                                        ? 'text-[var(--st-waiting)]'
                                        : 'text-muted-foreground/35 active:text-muted-foreground',
                                    )}
                                  >
                                    <Star className={cn('size-3.5', isStarred && 'fill-current')} />
                                  </button>
                                  <DropdownMenu>
                                    <DropdownMenuTrigger asChild>
                                      <button
                                        type="button"
                                        aria-label="更多操作"
                                        onClick={(e) => e.stopPropagation()}
                                        className="text-muted-foreground/60 hover:text-foreground flex size-7 shrink-0 items-center justify-center rounded-lg transition-colors"
                                      >
                                        <Ellipsis className="size-4" />
                                      </button>
                                    </DropdownMenuTrigger>
                                    <DropdownMenuContent
                                      align="end"
                                      onClick={(e) => e.stopPropagation()}
                                    >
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
                                        <Pencil className="size-3.5" /> 改备注名
                                      </DropdownMenuItem>
                                      <DropdownMenuItem onSelect={() => toggle(key)}>
                                        <Star className="size-3.5" /> {isStarred ? '取消置顶' : '置顶会话'}
                                      </DropdownMenuItem>
                                      <DropdownMenuSeparator />
                                      <DropdownMenuItem
                                        variant="destructive"
                                        onSelect={() =>
                                          void killSession({
                                            nodeIp: s.node_ip,
                                            name: s.name,
                                            displayName: title,
                                            onDone: refresh,
                                          })
                                        }
                                      >
                                        <Trash2 className="size-3.5" /> 结束会话
                                      </DropdownMenuItem>
                                    </DropdownMenuContent>
                                  </DropdownMenu>
                                  <MobileStatusIndicator
                                    state={st}
                                    provider={effectiveSessionProvider(s)}
                                    since={s.state_since}
                                  />
                                </div>
                              )
                            })}
                          </div>
                        )}
                      </div>
                    )
                  })
                )}
              </div>
            )}
          </section>
        </div>
      </div>
    )
  }

  // ---- Desktop Overview (calm Antigravity-toned strip + grouped cards inside persistent sidebar shell) ----
  return (
    <div className="scrollbar-sleek h-full w-full overflow-y-auto">
      <div className="mx-auto flex w-full max-w-[1280px] flex-col gap-3.5 px-5 py-4">
        {/* Compact inline status & machine filter bar */}
        <div className="flex flex-wrap items-center gap-2">
          <div className="inline-flex items-center gap-0.5 rounded-full bg-foreground/[0.055] p-[2px] ring-1 ring-foreground/[0.06] dark:bg-white/[0.055] dark:ring-white/[0.07]">
            <button
              type="button"
              onClick={() => setStFilter('')}
              aria-pressed={!stFilter}
              className={cn(
                'inline-flex h-7 items-center gap-1.5 rounded-full px-3 text-xs font-medium transition-all duration-150',
                !stFilter
                  ? 'bg-background text-foreground shadow-[0_1px_2px_rgba(0,0,0,0.12)] dark:bg-white/[0.13] dark:text-zinc-50'
                  : 'text-muted-foreground hover:text-foreground',
              )}
            >
              <span>全部</span>
              <span className="font-mono tabular-nums opacity-75">{all.length}</span>
            </button>
            {ST_TILES.map((t) => {
              const cnt = stateCounts[t.st] || 0
              const active = stFilter === t.st
              if (t.optional && cnt === 0 && !active) return null
              return (
                <button
                  key={t.st}
                  type="button"
                  onClick={() => setStFilter(active ? '' : t.st)}
                  aria-pressed={active}
                  className={cn(
                    'inline-flex h-7 items-center gap-1.5 rounded-full px-3 text-xs font-medium transition-all duration-150',
                    active
                      ? 'bg-background text-foreground shadow-[0_1px_2px_rgba(0,0,0,0.12)] dark:bg-white/[0.13] dark:text-zinc-50'
                      : 'text-muted-foreground hover:text-foreground',
                  )}
                >
                  <span>{t.label}</span>
                  <span className={cn('font-mono tabular-nums', cnt > 0 ? t.tone : 'opacity-50')}>
                    {cnt}
                  </span>
                </button>
              )
            })}
          </div>

          <div className="flex flex-wrap items-center gap-1">
            <Chip active={filter === ''} onClick={() => setFilter('')} label="所有机器" />
            {nodeIps.map((ip) => (
              <Chip
                key={ip}
                active={filter === ip}
                onClick={() => setFilter(filter === ip ? '' : ip)}
                label={nodeName(ip, nodes, labels)}
                count={counts[ip] || 0}
                dot={nodes[ip]?.color}
              />
            ))}
            <button
              type="button"
              onClick={() => openHostManager('hosts')}
              className="text-muted-foreground hover:text-foreground hover:bg-accent flex items-center gap-1 rounded-full px-2.5 py-1 text-xs transition-colors"
            >
              <Plus className="size-3.5" />
              添加机器
            </button>
          </div>

          <div className="ml-auto flex items-center gap-1.5">
            {filtered && (
              <button
                type="button"
                onClick={clearFilters}
                className="text-muted-foreground hover:text-foreground bg-muted flex items-center gap-1 rounded-full py-1 pr-2 pl-2.5 text-xs"
              >
                清除筛选
                <X className="size-3" />
              </button>
            )}
            <Hint label="立即刷新">
              <Button variant="ghost" size="icon" className="size-8" onClick={refresh} disabled={refreshing} aria-label="刷新">
                <RefreshCw className={cn('size-4', refreshing && 'animate-spin')} />
              </Button>
            </Hint>
            <Button
              size="sm"
              disabled={quickTerm.busy}
              onClick={() =>
                void quickTerm.spawn({
                  nodeIp: filter || undefined,
                  asNewWorkspace: true,
                })
              }
            >
              {quickTerm.busy ? <Loader2 className="animate-spin" /> : <Terminal />}
              新建终端
            </Button>
            <NewTabPopover
              asNewWorkspace
              align="end"
              initialNodeIp={filter || undefined}
              initialAdvanced
              trigger={
                <Button size="sm" variant="outline">
                  <Plus />
                  更多启动
                </Button>
              }
            />
          </div>
        </div>

        <div className="bg-card/80 border-border/70 flex flex-col rounded-2xl border">
          <div className="grid grid-cols-[repeat(auto-fill,minmax(260px,1fr))] gap-2.5 p-3.5">
            {loading && !roster && <SkeletonCards />}
            {error && (
              <div className="text-bad bg-bad-bg col-span-full m-2 rounded-md px-3 py-2 text-xs">{error}</div>
            )}
            {!loading &&
              groups.map((g) => (
                <div key={g.ip} className="contents">
                  <div className="col-span-full">
                    <GroupHeader
                      self={!!nodes[g.ip]?.self}
                      color={nodes[g.ip]?.color}
                      name={nodeName(g.ip, nodes, labels)}
                      host={(nodes[g.ip]?.hostname || '').split('.')[0]}
                      ip={g.ip}
                      agentStarted={nodes[g.ip]?.agentStarted}
                      sys={sysinfo[g.ip]}
                      board={roster?.version}
                      count={counts[g.ip] || 0}
                      onRename={() =>
                        setUi({ rename: { kind: 'node', key: g.ip, current: labels.nodes[g.ip]?.name || '', placeholder: g.ip } })
                      }
                    />
                  </div>
                  {g.rows.map((s) => {
                    const { session: enriched, activityApp } = enrichedSession(s)
                    return (
                      <OverviewSessionCard
                        key={sessKey(s)}
                        s={enriched}
                        activityApp={activityApp}
                        displayState={shownState(s)}
                        labels={labels}
                        starred={stars.has(sessKey(s))}
                        onToggleStar={toggle}
                        onOpen={openSession}
                        onChanged={refresh}
                        onRename={() =>
                          setUi({
                            rename: {
                              kind: 'session',
                              key: s.node_ip + '/' + s.name,
                              current: labels.sessions[s.node_ip + '/' + s.name]?.name || '',
                              placeholder: s.name,
                            },
                          })
                        }
                      />
                    )
                  })}
                </div>
              ))}
            {!loading && !error && rows.length === 0 && (filtered && all.length ? <NoMatch onClear={clearFilters} /> : <EmptyState />)}
          </div>
        </div>
      </div>
    </div>
  )
}

// Hover-revealed card controls: visible on hover/focus/touch or while menu is open.
const CARD_REVEAL =
  'opacity-0 group-hover:opacity-100 group-focus-within:opacity-100 touch:opacity-100 data-[state=open]:opacity-100'

function OverviewSessionCard({
  s,
  activityApp,
  displayState,
  labels,
  starred,
  onToggleStar,
  onOpen,
  onChanged,
  onRename,
}: {
  s: Session
  activityApp?: string
  displayState?: string
  labels: Labels
  starred: boolean
  onToggleStar: (id: string) => void
  onOpen: (s: Session) => void
  onChanged: () => void
  onRename: () => void
}) {
  const st = displayState || s.state
  const [confirmKill, setConfirmKill] = useState(false)
  const id = sessKey(s)
  const title = sessionDisplayTitle(s, labels.sessions[id]?.name)
  const prog = effectiveSessionProgram(s, activityApp)
  const liveStatus = sessionLiveStatusLabel(s, st)
  const cwd = effectiveSessionCwd(s)
  const lock = s.protected ? '受保护' : !s.writable ? '只读' : ''
  const firstPrompt = (s.first_prompt || '').trim()
  const summary = (s.summary || '')
    .split('\n')
    .map((l) => l.replace(/\s+$/, ''))
    .filter((l) => l.trim())
    .join('\n')
  const previewBody = firstPrompt && firstPrompt !== title ? firstPrompt : summary
  const runtimeLabel =
    s.runtime === 'structured'
      ? '原生对话'
      : s.runtime === 'native-pty'
        ? 'PTY'
        : s.runtime === 'tmux'
          ? 'tmux'
          : ''
  const meta = [s.job_name, s.gpus ? `${s.gpus} GPU` : '', s.role].filter(Boolean).join(' · ')
  const wp = [
    s.windows && s.windows > 1 ? `${s.windows} 窗口` : '',
    s.panes && s.panes > 1 ? `${s.panes} 分屏` : '',
  ]
    .filter(Boolean)
    .join(' · ')

  const kill = async () => {
    await killSession({
      nodeIp: s.node_ip,
      name: s.name,
      displayName: title,
      onDone: onChanged,
    })
  }

  return (
    <div
      role="button"
      tabIndex={0}
      title={`${title} · ${cwd} (${s.name})`}
      onClick={() => onOpen(s)}
      onKeyDown={(e) => e.target === e.currentTarget && e.key === 'Enter' && onOpen(s)}
      className="group bg-card hover:border-foreground/20 hover:bg-accent/35 relative flex h-[144px] cursor-pointer flex-col rounded-[14px] border border-border/75 p-3.5 text-left transition-colors"
    >
      <div className="flex items-center gap-2">
        <span className="relative flex shrink-0 items-center justify-center">
          <ProgramIcon program={prog} size="sm" />
          {(isSignalState(st) || st === 'dormant') && (
            <span
              data-state={st}
              aria-label={st === 'dormant' ? '休眠 · 待唤醒' : undefined}
              className="bg-card absolute -right-0.5 -bottom-0.5 flex items-center justify-center rounded-full p-[1px]"
            >
              <StatusDot state={st} className="size-1.5" />
            </span>
          )}
        </span>
        <span
          onDoubleClick={(e) => {
            e.stopPropagation()
            onRename()
          }}
          title={`双击改备注名 · ${s.name}`}
          className="min-w-0 flex-1 truncate text-[14px] font-semibold tracking-tight"
        >
          {title}
        </span>
        <button
          aria-label={starred ? '取消星标' : '星标（置顶）'}
          onClick={(e) => {
            e.stopPropagation()
            onToggleStar(id)
          }}
          className={cn(
            'flex size-6 shrink-0 items-center justify-center rounded-full transition-opacity',
            starred
              ? 'text-warn opacity-100'
              : cn('text-muted-foreground hover:bg-muted hover:text-foreground', CARD_REVEAL),
          )}
        >
          <Star className="size-4" fill={starred ? 'currentColor' : 'none'} />
        </button>
        <ConfirmPopover
          anchorOnly
          open={confirmKill}
          onOpenChange={setConfirmKill}
          title={`结束 ${title}？`}
          desc={sessionStopConfirmText(s.runtime)}
          confirmLabel="结束会话"
          run={kill}
        >
          <span className="inline-flex shrink-0">
            <DropdownMenu modal={false}>
              <DropdownMenuTrigger asChild>
                <button
                  aria-label="更多操作"
                  onClick={(e) => e.stopPropagation()}
                  className={cn(
                    'text-muted-foreground hover:bg-muted hover:text-foreground data-[state=open]:bg-muted flex size-6 items-center justify-center rounded-full transition-opacity',
                    confirmKill ? 'opacity-100' : CARD_REVEAL,
                  )}
                >
                  <Ellipsis className="size-4" />
                </button>
              </DropdownMenuTrigger>
              <DropdownMenuContent
                align="end"
                className="min-w-36 whitespace-nowrap"
                onClick={(e) => e.stopPropagation()}
                onCloseAutoFocus={(e) => e.preventDefault()}
              >
                <DropdownMenuItem onSelect={onRename}>
                  <Pencil /> 改备注名
                </DropdownMenuItem>
                <DropdownMenuItem onSelect={() => onToggleStar(id)}>
                  <Star /> {starred ? '取消星标' : '星标（置顶）'}
                </DropdownMenuItem>
                <DropdownMenuSeparator />
                <DropdownMenuItem
                  variant="destructive"
                  onSelect={() => requestAnimationFrame(() => setConfirmKill(true))}
                >
                  <Trash2 /> 结束会话…
                </DropdownMenuItem>
              </DropdownMenuContent>
            </DropdownMenu>
          </span>
        </ConfirmPopover>
        <span
          className={cn(
            'text-muted-foreground bg-foreground/[0.05] shrink-0 rounded-full px-2 py-0.5 text-[11px] whitespace-nowrap',
            STATE_TAG[st],
          )}
        >
          {liveStatus}
        </span>
      </div>

      {previewBody ? (
        <div className="mt-2 min-h-0 flex-1">
          <div className="text-muted-foreground line-clamp-3 text-[12px] leading-[1.48] break-words whitespace-pre-wrap">
            {previewBody}
          </div>
        </div>
      ) : (
        <div className="text-muted-foreground/55 mt-2 flex-1 font-mono text-[11.5px] truncate">
          {cwd}
        </div>
      )}

      {(runtimeLabel || meta || lock || wp || cwd) && (
        <div className="mt-1.5 flex items-center gap-1.5 text-[10.5px] text-muted-foreground/85">
          {runtimeLabel && (
            <span className="shrink-0 font-medium text-muted-foreground">{runtimeLabel}</span>
          )}
          {lock && (
            <span className="shrink-0 rounded border border-border/80 px-1 py-0 text-[10px] text-muted-foreground">
              {lock}
            </span>
          )}
          {wp && (
            <span className="shrink-0 text-muted-foreground/80">
              {(runtimeLabel || lock) && '· '}
              {wp}
            </span>
          )}
          {meta && (
            <span className="min-w-0 shrink truncate text-muted-foreground/80">
              {(runtimeLabel || lock || wp) && '· '}
              {meta}
            </span>
          )}
          {cwd && (
            <span
              title={cwd}
              className="text-muted-foreground/65 ml-auto min-w-0 max-w-[56%] shrink-0 truncate pl-1 font-mono text-[10px] [direction:rtl]"
            >
              {cwd}
            </span>
          )}
        </div>
      )}
    </div>
  )
}

// Fixed-height placeholders while the first roster loads, so the grid doesn't jump.
function SkeletonCards() {
  return (
    <>
      {Array.from({ length: 6 }, (_, i) => (
        <div key={i} className="bg-muted/60 h-[140px] animate-pulse rounded-xl" />
      ))}
    </>
  )
}

// First run / no sessions anywhere: the three ways to get one, right here.
function EmptyState() {
  return (
    <div className="col-span-full flex flex-col items-center gap-3 px-4 py-12 text-center">
      <TerminalSquare className="text-muted-foreground size-8" />
      <div className="flex flex-col gap-1">
        <div className="text-sm font-medium">还没有会话</div>
        <div className="text-muted-foreground text-xs">新建一个，或把机器上已有的 tmux 会话纳入管理。</div>
      </div>
      <div className="flex flex-wrap justify-center gap-2">
        <NewTabPopover
          asNewWorkspace
          trigger={
            <Button size="sm">
              <Plus /> 新建终端 / 会话
            </Button>
          }
        />
        <Button variant="outline" size="sm" onClick={() => openHostManager('adopt')}>
          <Import /> 接管已有会话
        </Button>
        <Button variant="outline" size="sm" onClick={() => openHostManager('hosts')}>
          <Server /> 添加机器
        </Button>
      </div>
    </div>
  )
}

function NoMatch({ onClear }: { onClear: () => void }) {
  return (
    <div className="text-muted-foreground col-span-full flex flex-col items-center gap-2 p-8 text-sm">
      没有符合筛选的会话
      <Button variant="outline" size="sm" onClick={onClear}>
        清除筛选
      </Button>
    </div>
  )
}

function Chip({
  active,
  onClick,
  label,
  count,
  dot,
}: {
  active: boolean
  onClick: () => void
  label: string
  count?: number
  dot?: string
}) {
  return (
    <button
      onClick={onClick}
      aria-pressed={active}
      className={cn(
        'flex items-center gap-1.5 rounded-full px-3 py-1 text-xs transition-colors',
        active ? 'bg-card text-foreground border' : 'text-muted-foreground hover:text-foreground hover:bg-accent',
      )}
    >
      {dot && <span className="size-1.5 rounded-full" style={{ background: dot }} />}
      <span>{label}</span>
      {count != null && <span className="text-muted-foreground tabular-nums">{count}</span>}
    </button>
  )
}

// ---- per-machine health ---------------------------------------------------------------------

const LEVEL_TEXT = ['', 'text-warn', 'text-bad'] as const

function Metric({ item }: { item: NodeHealthItem }) {
  return (
    <span className="bg-muted/70 inline-flex items-center gap-1 rounded px-1.5 py-0.5 text-[11px]">
      <span className="text-muted-foreground">{item.label}</span>
      <span className="tabular-nums">
        <span className={LEVEL_TEXT[item.level]}>{item.value}</span>
        {item.sub && <span className="text-muted-foreground">{item.sub}</span>}
      </span>
    </span>
  )
}

// Machine metrics in the group header. Wide screens: the full load / mem / disk / gpu strip
// (values turn amber/red as usage climbs). Narrow screens: one health dot that opens the same
// numbers in a popover — and once anything crosses a threshold it says so in words.
// Tinted blocks, no one-sided edges ([[kore-ui-no-one-sided-edges]]).
function SysStrip({ sys }: { sys?: NodeMetrics }) {
  const h = computeNodeHealth(sys)
  if (!h) return null
  const dot = ['var(--ok)', 'var(--warn)', 'var(--bad)'][h.level]
  return (
    <>
      <div className="hidden shrink-0 items-center gap-1 lg:flex">
        {h.items.map((it) => (
          <Metric key={it.label} item={it} />
        ))}
      </div>
      <Popover>
        <PopoverTrigger asChild>
          <button
            aria-label="机器资源"
            className="hover:bg-accent flex shrink-0 items-center gap-1 rounded px-1 py-0.5 text-[11px] lg:hidden"
          >
            <span className="size-2 rounded-full" style={{ background: dot }} />
            {h.level > 0 && <span className={LEVEL_TEXT[h.level]}>{h.level === 2 ? '资源告急' : '资源偏高'}</span>}
          </button>
        </PopoverTrigger>
        <PopoverContent align="start" className="w-auto">
          <div className="flex flex-wrap gap-1">
            {h.items.map((it) => (
              <Metric key={it.label} item={it} />
            ))}
          </div>
        </PopoverContent>
      </Popover>
    </>
  )
}

// Client build vs the board's. The board's own version lives in the top bar, and its PATH `kore`
// can differ from the running build — so it isn't shown/flagged on the self node.
function VersionChip({ ver, board }: { ver?: string; board?: string }) {
  if (!ver) return null
  const stale = versionLt(ver, board)
  return (
    <span
      title={stale ? `版本落后，建议升级到 ${board}` : undefined}
      className={cn(
        'hidden shrink-0 items-center gap-1 rounded px-1.5 py-0.5 text-[11px] tabular-nums sm:inline-flex',
        stale ? 'bg-warn-bg text-warn' : 'bg-muted/70 text-muted-foreground',
      )}
    >
      {ver.startsWith('v') ? ver : 'v' + ver}
      {stale && <span>·旧</span>}
    </span>
  )
}

function GroupHeader({
  self,
  color,
  name,
  host,
  ip,
  agentStarted,
  sys,
  board,
  count,
  onRename,
}: {
  self: boolean
  color?: string
  name: string
  host: string
  ip: string
  agentStarted?: number
  sys?: NodeMetrics
  board?: string
  count: number
  onRename: () => void
}) {
  return (
    <div className="text-muted-foreground bg-card sticky top-0 z-[1] flex items-center gap-2 overflow-hidden px-4 pt-3.5 pb-1.5 text-[12px]">
      <Server className="size-3.5 shrink-0 opacity-75" />
      {/* tinted role chip in the machine's colour, foreground text — legible in both themes */}
      <span
        className="text-foreground shrink-0 rounded px-1.5 py-0.5 text-[11px] font-semibold"
        style={{ background: `color-mix(in srgb, ${color || 'var(--muted-foreground)'} 22%, transparent)` }}
      >
        {self ? 'server' : 'client'}
      </span>
      <button onClick={onRename} title="改机器备注名" className="text-foreground hover:bg-accent shrink-0 rounded px-1 font-semibold whitespace-nowrap">
        {name}
      </button>
      {host && <span className="hidden min-w-0 truncate sm:inline">{host}</span>}
      <span className="hidden shrink-0 font-mono sm:inline">{ip}</span>
      <SysStrip sys={sys} />
      {!self && <VersionChip ver={sys?.kore_version} board={board} />}
      <span className="ml-auto shrink-0 tabular-nums">{count} 个</span>
      <NodeActions self={self} ip={ip} agentStarted={agentStarted} />
    </div>
  )
}

// A privileged lifecycle action: an icon button that opens the shared ConfirmPopover. The server
// builds the command; we only name the target. The node drops offline briefly as its agent/board
// is replaced — the roster poll shows it come back, so we don't block on the response.
function NodeAction({
  icon: Icon,
  title,
  desc,
  confirmLabel,
  toastMsg,
  run,
  onFired,
}: {
  icon: typeof RotateCw
  title: string
  desc: string
  confirmLabel: string
  toastMsg: string
  run: () => Promise<unknown>
  onFired?: () => void
}) {
  return (
    <ConfirmPopover
      hint={title}
      title={title}
      desc={desc}
      confirmLabel={confirmLabel}
      run={async () => {
        await run()
        onFired?.()
        toast(toastMsg, { description: '这台机器会短暂掉线重连，稍候自动恢复' })
      }}
    >
      <button
        aria-label={title}
        onClick={(e) => e.stopPropagation()}
        className="text-muted-foreground hover:bg-accent hover:text-foreground data-[state=open]:bg-accent flex shrink-0 items-center rounded px-1 py-0.5 transition-colors"
      >
        <Icon className="size-3.5" />
      </button>
    </ConfirmPopover>
  )
}

// Per-machine lifecycle controls in the group header: a client can be restarted or upgraded;
// the server (self) can be upgraded-and-restarted. All go through the WB-gated node endpoints.
// After a client action we WATCH the node's agent_started: it only changes when the agent
// process actually bounced, so "重启中…" → "已重启 ✓" is real confirmation (the restart is too
// fast to see otherwise). We force-refresh the roster during the watch so that signal lands.
function NodeActions({ self, ip, agentStarted }: { self: boolean; ip: string; agentStarted?: number }) {
  const { refresh } = useRosterCtx()
  const refreshRef = useRef(refresh)
  useEffect(() => {
    refreshRef.current = refresh
  }, [refresh])
  // 'watching' only when the node reports agent_started (new client) so a real bounce can be
  // confirmed; 'sent' is the honest fallback for an old client that never reports it (or a
  // watch that timed out) — we dispatched the command but can't prove the restart.
  const [phase, setPhase] = useState<'idle' | 'watching' | 'done' | 'sent'>('idle')
  const before = useRef<number | null>(null)

  // Poll (force) while watching, capped so a node that never comes back doesn't poll forever.
  useEffect(() => {
    if (phase !== 'watching') return
    let n = 0
    const iv = setInterval(() => {
      refreshRef.current()
      if (++n >= 18) setPhase('sent') // ~36s without a changed agent_started → just "已下发"
    }, 2000)
    return () => clearInterval(iv)
  }, [phase])

  // agent_started changed → the agent really bounced.
  useEffect(() => {
    if (phase === 'watching' && agentStarted != null && before.current != null && agentStarted !== before.current)
      setPhase('done')
  }, [phase, agentStarted])

  // auto-clear the transient confirmations
  useEffect(() => {
    if (phase === 'done' || phase === 'sent') {
      const to = setTimeout(() => setPhase('idle'), phase === 'done' ? 2500 : 3000)
      return () => clearTimeout(to)
    }
  }, [phase])

  const startWatch = () => {
    refreshRef.current()
    if (agentStarted == null) {
      setPhase('sent') // old client: no started_at to watch — show 已下发, don't hang on 重启中
      return
    }
    before.current = agentStarted
    setPhase('watching')
  }

  return (
    <div className="flex shrink-0 items-center gap-1">
      {phase === 'watching' && (
        <span className="text-warn flex items-center gap-1 text-[11px]">
          <RotateCw className="size-3 animate-spin" />
          重启中…
        </span>
      )}
      {phase === 'done' && <span className="text-ok text-[11px] font-medium">已重启 ✓</span>}
      {phase === 'sent' && <span className="text-muted-foreground text-[11px]">已下发</span>}
      {!self && (
        <NodeAction
          icon={RotateCw}
          title="重启 agent"
          desc="重启这台机器的 kore agent。它会短暂掉线并自动重连；正在运行的 tmux / Claude 会话不受影响。"
          confirmLabel="重启"
          toastMsg="正在重启 agent"
          run={() => kNode('node', 'restart', { node_ip: ip })}
          onFired={startWatch}
        />
      )}
      <NodeAction
        icon={CircleFadingArrowUp}
        title={self ? '升级并重启 server' : '升级并重启该 client'}
        desc={
          self
            ? '拉取最新 kore 代码并重启本机板子。看板会短暂断开并自动重连；tmux / Claude 会话不受影响。'
            : '在这台机器上拉取最新 kore 代码并重启其 agent。期间它短暂掉线自动重连；tmux / Claude 会话不受影响。'
        }
        confirmLabel="升级并重启"
        toastMsg={self ? '正在升级并重启 server' : '正在升级并重启该 client'}
        run={() => (self ? kNode('server', 'upgrade') : kNode('node', 'upgrade', { node_ip: ip }))}
        onFired={self ? undefined : startWatch}
      />
    </div>
  )
}
