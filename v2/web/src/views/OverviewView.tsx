import { useEffect, useMemo, useState } from 'react'
import {
  ChevronRight, Folder, LayoutGrid, Loader2, Plus, RefreshCw, Search, Server, Terminal, TerminalSquare, X,
} from 'lucide-react'
import { BrandMark } from '@/components/icons/BrandMark'
import { ProgramIcon } from '@/components/icons/ProgramIcon'
import { StatusDot, isSignalState } from '@/components/icons/StatusDot'
import { appStore, useAppStore } from '@/core/store'
import type { ActivityRecord, HostNode, SessionBlock, SessionState } from '@/core/types'
import { basenamePath, cn } from '@/core/utils'
import {
  GroupHeader, OverviewSessionCard, ST_TILES, STATE_LABEL, activityStateToSession,
  fmtRelativeAge, nodeColor, stateRank, toVisualState, type StFilter,
} from '@/views/OverviewCards'

export function OverviewView({
  mobile = false,
  onSwitchToProjects,
}: {
  mobile?: boolean
  onSwitchToProjects?: () => void
} = {}) {
  const { roster, sysinfo, activities } = useAppStore()
  const [refreshing, setRefreshing] = useState(false)
  const [spawning, setSpawning] = useState(false)
  const [nodeFilter, setNodeFilter] = useState('')
  const [stFilter, setStFilter] = useState<StFilter>('')
  const [mobileSearchOpen, setMobileSearchOpen] = useState(false)
  const [mobileQuery, setMobileQuery] = useState('')
  const [collapsedNodes, setCollapsedNodes] = useState<Record<string, boolean>>({})

  useEffect(() => {
    void appStore.refreshSysinfo()
    const timer = window.setInterval(() => void appStore.refreshSysinfo(), 10_000)
    return () => window.clearInterval(timer)
  }, [])

  const nodes = useMemo(() => roster?.nodes ?? [], [roster])
  const nodeMap = useMemo(() => {
    const m = new Map<string, HostNode>()
    for (const n of nodes) m.set(n.node_ip, n)
    return m
  }, [nodes])
  const unreachable = useMemo(() => new Set(roster?.unreachable_nodes ?? []), [roster])

  const activityBySession = useMemo(() => {
    const m = new Map<string, ActivityRecord>()
    for (const a of activities) {
      const k = `${a.node_ip}/${a.name}`
      const prev = m.get(k)
      if (!prev || a.priority > prev.priority || a.updated_at > prev.updated_at) m.set(k, a)
    }
    return m
  }, [activities])

  const allSessions = useMemo(() => (roster?.sessions ?? []).filter((s) => !s.ephemeral), [roster])

  const resolvedState = (s: SessionBlock): SessionState => {
    const rec = activityBySession.get(`${s.node_ip}/${s.name}`)
    const live = activityStateToSession(rec?.state)
    if (!live) return s.state
    return stateRank(live) < stateRank(s.state) ? live : s.state
  }

  const countByNode = useMemo(() => {
    const m: Record<string, number> = {}
    for (const s of allSessions) m[s.node_ip] = (m[s.node_ip] || 0) + 1
    return m
  }, [allSessions])

  const stateCounts = useMemo(() => {
    const m: Record<string, number> = {}
    for (const s of allSessions) {
      const st = resolvedState(s)
      m[st] = (m[st] || 0) + 1
    }
    return m
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [allSessions, activityBySession])

  const sortedNodes = useMemo(
    () => [...nodes].sort((a, b) => (a.self !== b.self ? (a.self ? -1 : 1) : appStore.nodeLabel(a.node_ip).localeCompare(appStore.nodeLabel(b.node_ip)))),
    [nodes],
  )

  const nodeRank = useMemo(() => {
    const r = new Map<string, number>()
    sortedNodes.forEach((n, i) => r.set(n.node_ip, i))
    return r
  }, [sortedNodes])

  const filteredSessions = useMemo(() => {
    const q = mobile ? mobileQuery.trim().toLowerCase() : ''
    return allSessions
      .filter((s) => {
        if (nodeFilter && s.node_ip !== nodeFilter) return false
        if (stFilter && resolvedState(s) !== stFilter) return false
        if (q) {
          const hay = `${appStore.sessionTitle(s)} ${s.name} ${s.live_cwd || s.cwd || ''} ${s.provider || ''} ${s.first_prompt || ''} ${appStore.nodeLabel(s.node_ip)}`.toLowerCase()
          if (!hay.includes(q)) return false
        }
        return true
      })
      .sort((a, b) => {
        const na = nodeRank.get(a.node_ip) ?? 999
        const nb = nodeRank.get(b.node_ip) ?? 999
        return na !== nb ? na - nb : stateRank(resolvedState(a)) - stateRank(resolvedState(b))
      })
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [allSessions, nodeFilter, stFilter, mobile, mobileQuery, nodeRank, activityBySession])

  const groups = useMemo(() => {
    const out: Array<{ ip: string; rows: SessionBlock[] }> = []
    for (const s of filteredSessions) {
      const last = out[out.length - 1]
      if (last && last.ip === s.node_ip) last.rows.push(s)
      else out.push({ ip: s.node_ip, rows: [s] })
    }
    return out
  }, [filteredSessions])

  const hasFilters = Boolean(nodeFilter || stFilter)
  const clearFilters = () => { setNodeFilter(''); setStFilter(''); setMobileQuery('') }

  async function handleRefresh() {
    setRefreshing(true)
    try { await Promise.all([appStore.refreshRoster(), appStore.refreshSysinfo()]) } finally { setRefreshing(false) }
  }

  async function handleNewTerminal(targetIp?: string) {
    setSpawning(true)
    try {
      await appStore.launchTerminal({ node_ip: targetIp || nodeFilter || undefined, asNewWorkspace: true })
      appStore.setMainView('workspace')
      appStore.setMobileTab('stage')
    } finally { setSpawning(false) }
  }

  function jumpSession(s: SessionBlock) {
    appStore.openSession(s)
    appStore.setMainView('workspace')
    appStore.setMobileTab('stage')
  }

  const switchToProjects = onSwitchToProjects ?? (() => appStore.setMobileTab('projects'))

  if (mobile) {
    return (
      <div className="flex h-full w-full flex-col overflow-hidden bg-[var(--app-canvas)] text-foreground">
        <header className="safe-top flex min-h-[52px] shrink-0 items-center gap-2 border-b border-border/50 bg-[var(--app-canvas)] px-3.5 select-none">
          <BrandMark className="size-5 shrink-0 text-[var(--claude)]" />
          <div className="agy-onyx-well inline-flex items-center rounded-full p-[2px]">
            <button type="button" onClick={switchToProjects} className="inline-flex h-7 items-center gap-1 rounded-full px-2.5 text-xs font-medium text-muted-foreground transition-colors hover:text-foreground cursor-pointer">
              <Folder className="size-3.5" /><span>项目</span>
            </button>
            <button type="button" aria-current="page" className="agy-onyx-key inline-flex h-7 items-center gap-1 rounded-full px-2.5 text-xs font-medium text-foreground cursor-pointer">
              <LayoutGrid className="size-3.5" /><span>总览</span>
            </button>
          </div>
          <div className="ml-auto flex items-center gap-0.5">
            <button
              type="button"
              onClick={() => { setMobileSearchOpen((v) => !v); if (mobileSearchOpen) setMobileQuery('') }}
              aria-label="搜索会话"
              className={cn('flex size-9 items-center justify-center rounded-xl transition-colors cursor-pointer', mobileSearchOpen ? 'bg-accent text-foreground' : 'text-muted-foreground hover:bg-accent hover:text-foreground')}
            >
              <Search className="size-[18px]" strokeWidth={1.85} />
            </button>
            <button type="button" onClick={() => void handleRefresh()} disabled={refreshing} aria-label="刷新" className="flex size-9 items-center justify-center rounded-xl text-muted-foreground transition-colors hover:bg-accent hover:text-foreground disabled:opacity-50 cursor-pointer">
              <RefreshCw className={cn('size-[18px]', refreshing && 'animate-spin')} strokeWidth={1.85} />
            </button>
            <button type="button" onClick={() => void handleNewTerminal()} disabled={spawning} aria-label="新建终端" className="flex size-9 items-center justify-center rounded-xl text-muted-foreground transition-colors hover:bg-accent hover:text-foreground disabled:opacity-50 cursor-pointer">
              {spawning ? <Loader2 className="size-[18px] animate-spin" /> : <Plus className="size-[18px]" strokeWidth={1.85} />}
            </button>
          </div>
        </header>

        {mobileSearchOpen && (
          <div className="border-b border-border/50 px-4 py-2">
            <div className="flex h-10 items-center gap-2 rounded-xl bg-muted/60 px-3">
              <Search className="size-4 shrink-0 text-muted-foreground/70" />
              <input value={mobileQuery} onChange={(e) => setMobileQuery(e.target.value)} placeholder="搜索会话、目录、机器…" autoFocus className="min-w-0 flex-1 bg-transparent text-[16px] text-foreground placeholder:text-muted-foreground/65 outline-none" />
              {mobileQuery && (
                <button type="button" onClick={() => setMobileQuery('')} aria-label="清空搜索" className="flex size-6 items-center justify-center rounded-full text-muted-foreground">
                  <X className="size-4" />
                </button>
              )}
            </div>
          </div>
        )}

        <div className="scrollbar-sleek safe-bottom min-h-0 flex-1 overflow-y-auto px-4 pt-3 pb-8">
          <div className="mb-3 flex items-center gap-1.5 overflow-x-auto [scrollbar-width:none]">
            <button type="button" onClick={() => setStFilter('')} className={cn('shrink-0 rounded-full px-2.5 py-1 text-xs font-medium transition-colors cursor-pointer', !stFilter ? 'bg-primary text-primary-foreground' : 'bg-muted/70 text-muted-foreground')}>
              全部 {allSessions.length}
            </button>
            {ST_TILES.map((t) => {
              const cnt = stateCounts[t.st] || 0
              if (cnt === 0 && stFilter !== t.st) return null
              return (
                <button key={t.st} type="button" onClick={() => setStFilter(stFilter === t.st ? '' : t.st)} className={cn('shrink-0 rounded-full px-2.5 py-1 text-xs font-medium transition-colors cursor-pointer', stFilter === t.st ? 'bg-primary text-primary-foreground' : 'bg-muted/70 text-muted-foreground')}>
                  {t.label} {cnt}
                </button>
              )
            })}
          </div>

          {groups.length === 0 ? (
            <div className="flex flex-col items-center gap-2.5 py-12 text-center text-xs text-muted-foreground">
              <TerminalSquare className="size-8 opacity-50" />
              <span>{hasFilters || mobileQuery ? '没有符合筛选的会话' : '还没有运行中的会话'}</span>
              {hasFilters || mobileQuery ? (
                <button type="button" onClick={clearFilters} className="h-8 rounded-lg border border-border bg-card px-3 text-xs text-foreground hover:bg-accent cursor-pointer">清除筛选</button>
              ) : (
                <button type="button" onClick={() => void handleNewTerminal()} className="h-8 rounded-lg bg-primary px-3 text-xs font-medium text-primary-foreground cursor-pointer">新建终端</button>
              )}
            </div>
          ) : (
            <div className="flex flex-col gap-4">
              {groups.map((g) => {
                const isClosed = Boolean(collapsedNodes[g.ip]) && !mobileQuery
                const nLabel = appStore.nodeLabel(g.ip)
                return (
                  <div key={g.ip} className="flex flex-col">
                    <div className="flex items-center justify-between py-1">
                      <button type="button" onClick={() => setCollapsedNodes((p) => ({ ...p, [g.ip]: !p[g.ip] }))} className="flex min-w-0 flex-1 items-center gap-2 text-left text-[14.5px] font-medium text-foreground/85 cursor-pointer">
                        <ChevronRight className={cn('size-3.5 shrink-0 text-muted-foreground transition-transform duration-150', !isClosed && 'rotate-90')} />
                        <Server className="size-3.5 shrink-0 text-muted-foreground" />
                        <span className="truncate">{nLabel}</span>
                      </button>
                      <button type="button" onClick={() => void handleNewTerminal(g.ip)} aria-label={`在 ${nLabel} 新建终端`} className="flex size-7 items-center justify-center rounded-lg text-muted-foreground hover:text-foreground cursor-pointer">
                        <Plus className="size-4" />
                      </button>
                    </div>
                    {!isClosed && (
                      <div className="flex flex-col pl-4">
                        {g.rows.map((s) => {
                          const key = `${s.node_ip}/${s.name}`
                          const st = resolvedState(s)
                          const visualSt = toVisualState(st)
                          const rec = activityBySession.get(key)
                          const title = appStore.sessionTitle(s)
                          const prog = rec?.app || s.detected_provider || s.provider || s.fg_process || 'shell'
                          const cwdBase = basenamePath(s.live_cwd || s.cwd || '~')
                          const age = fmtRelativeAge(s.state_since)
                          return (
                            <button key={key} type="button" onClick={() => jumpSession(s)} className="-mx-2 flex items-center gap-2.5 rounded-xl px-2.5 py-2.5 text-left transition-colors active:bg-accent cursor-pointer">
                              <ProgramIcon program={prog} size="md" />
                              <div className="min-w-0 flex-1">
                                <div className="truncate text-[15px] leading-snug font-medium text-foreground">{title}</div>
                                <div className="mt-0.5 truncate text-[12px] text-muted-foreground/75">
                                  {[STATE_LABEL[st] || st, cwdBase !== title ? cwdBase : ''].filter(Boolean).join(' · ')}
                                </div>
                              </div>
                              <div className="flex shrink-0 items-center gap-2">
                                {isSignalState(visualSt) || visualSt === 'dormant' ? (
                                  <StatusDot state={visualSt} className="size-2.5" />
                                ) : age ? (
                                  <span className="font-mono text-[12px] tabular-nums text-muted-foreground/75">{age}</span>
                                ) : null}
                              </div>
                            </button>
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
      </div>
    )
  }

  return (
    <div className="scrollbar-sleek h-full w-full overflow-y-auto bg-[var(--app-canvas)] p-4 text-foreground sm:p-5">
      <div className="mx-auto flex w-full max-w-[1280px] flex-col gap-3.5">
        <div className="flex flex-wrap items-center gap-2">
          <div className="agy-onyx-well inline-flex items-center gap-0.5 rounded-full p-[2px]">
            <button
              type="button"
              onClick={() => setStFilter('')}
              aria-pressed={!stFilter}
              className={cn('inline-flex h-7 items-center gap-1.5 rounded-full px-3 text-xs font-medium transition-all duration-150 cursor-pointer', !stFilter ? 'agy-onyx-key text-foreground' : 'text-muted-foreground hover:text-foreground')}
            >
              <span>全部</span><span className="font-mono tabular-nums opacity-75">{allSessions.length}</span>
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
                  className={cn('inline-flex h-7 items-center gap-1.5 rounded-full px-3 text-xs font-medium transition-all duration-150 cursor-pointer', active ? 'agy-onyx-key text-foreground' : 'text-muted-foreground hover:text-foreground')}
                >
                  <span>{t.label}</span>
                  <span className={cn('font-mono tabular-nums', cnt > 0 ? t.tone : 'opacity-50')}>{cnt}</span>
                </button>
              )
            })}
          </div>

          <div className="flex flex-wrap items-center gap-1">
            <button
              type="button"
              onClick={() => setNodeFilter('')}
              aria-pressed={nodeFilter === ''}
              className={cn('flex items-center gap-1.5 rounded-full px-3 py-1 text-xs transition-colors cursor-pointer', nodeFilter === '' ? 'border border-border bg-card text-foreground' : 'text-muted-foreground hover:bg-accent hover:text-foreground')}
            >
              所有机器
            </button>
            {sortedNodes.map((n) => {
              const active = nodeFilter === n.node_ip
              const dotColor = unreachable.has(n.node_ip) ? 'var(--bad)' : nodeColor(n.node_ip, n.self)
              return (
                <button
                  key={n.node_ip}
                  type="button"
                  onClick={() => setNodeFilter(active ? '' : n.node_ip)}
                  aria-pressed={active}
                  className={cn('flex items-center gap-1.5 rounded-full px-3 py-1 text-xs transition-colors cursor-pointer', active ? 'border border-border bg-card text-foreground' : 'text-muted-foreground hover:bg-accent hover:text-foreground')}
                >
                  <span className="size-1.5 rounded-full" style={{ background: dotColor }} />
                  <span>{appStore.nodeLabel(n.node_ip)}</span>
                  <span className="tabular-nums text-muted-foreground">{countByNode[n.node_ip] || 0}</span>
                </button>
              )
            })}
          </div>

          <div className="ml-auto flex items-center gap-1.5">
            {hasFilters && (
              <button type="button" onClick={clearFilters} className="flex items-center gap-1 rounded-full bg-muted py-1 pr-2 pl-2.5 text-xs text-muted-foreground hover:text-foreground cursor-pointer">
                清除筛选 <X className="size-3" />
              </button>
            )}
            <button
              type="button"
              onClick={() => void handleRefresh()}
              disabled={refreshing}
              aria-label="刷新"
              className="inline-flex h-8 items-center gap-1.5 rounded-lg border border-border/75 bg-card/80 px-2.5 text-xs font-medium text-muted-foreground transition-colors hover:bg-accent hover:text-foreground disabled:opacity-50 cursor-pointer"
            >
              <RefreshCw className={cn('size-3.5', refreshing && 'animate-spin')} /><span>刷新</span>
            </button>
            <button
              type="button"
              disabled={spawning}
              onClick={() => void handleNewTerminal()}
              className="inline-flex h-8 items-center gap-1.5 rounded-lg bg-primary px-3 text-xs font-medium text-primary-foreground transition-opacity hover:opacity-90 disabled:opacity-50 cursor-pointer"
            >
              {spawning ? <Loader2 className="size-3.5 animate-spin" /> : <Terminal className="size-3.5" />}
              <span>新建终端</span>
            </button>
          </div>
        </div>

        <div className="rounded-2xl border border-border/70 bg-card/80 p-3.5">
          <div className="grid grid-cols-[repeat(auto-fill,minmax(260px,1fr))] gap-2.5">
            {groups.map((g) => {
              const node = nodeMap.get(g.ip)
              const online = !unreachable.has(g.ip)
              return (
                <div key={g.ip} className="contents">
                  <GroupHeader
                    node={node ?? { node_ip: g.ip }}
                    color={nodeColor(g.ip, node?.self)}
                    metrics={sysinfo[g.ip]}
                    count={g.rows.length}
                    online={online}
                    onNewTerm={() => void handleNewTerminal(g.ip)}
                    onBrowseFiles={() => {
                      appStore.openFiles(g.ip, '~')
                      appStore.setMainView('workspace')
                      appStore.setMobileTab('stage')
                    }}
                  />
                  {g.rows.map((s) => (
                    <OverviewSessionCard
                      key={`${s.node_ip}/${s.name}`}
                      s={s}
                      st={resolvedState(s)}
                      activity={activityBySession.get(`${s.node_ip}/${s.name}`)}
                      onOpen={jumpSession}
                    />
                  ))}
                </div>
              )
            })}

            {groups.length === 0 && (
              <div className="col-span-full flex flex-col items-center gap-3 px-4 py-12 text-center">
                <TerminalSquare className="size-8 text-muted-foreground/70" />
                {hasFilters && allSessions.length > 0 ? (
                  <>
                    <div className="text-sm text-muted-foreground">没有符合筛选的会话</div>
                    <button type="button" onClick={clearFilters} className="h-8 rounded-lg border border-border bg-card px-3 text-xs font-medium text-foreground hover:bg-accent cursor-pointer">清除筛选</button>
                  </>
                ) : (
                  <>
                    <div className="flex flex-col gap-1">
                      <div className="text-sm font-medium text-foreground">还没有会话</div>
                      <div className="text-xs text-muted-foreground">新建一个 Native PTY 终端或 Agent 会话，或接入更多机器。</div>
                    </div>
                    <button type="button" disabled={spawning} onClick={() => void handleNewTerminal()} className="inline-flex h-8 items-center gap-1.5 rounded-lg bg-primary px-3.5 text-xs font-medium text-primary-foreground hover:opacity-90 cursor-pointer">
                      <Plus className="size-3.5" /><span>新建终端</span>
                    </button>
                  </>
                )}
              </div>
            )}
          </div>
        </div>
      </div>
    </div>
  )
}
