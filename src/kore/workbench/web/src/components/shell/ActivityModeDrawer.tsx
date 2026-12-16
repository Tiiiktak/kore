// REX-45: Cross-host Activity Mode panel grouping By Priority or By Session,
// deterministic progress pies, bouncing blocked/error icons (respecting prefers-reduced-motion),
// clean ellipsis subtitles, Mute Tab & Mark as Unread controls, click-to-jump.

import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import {
  AlertCircle,
  Bell,
  BellOff,
  Check,
  CheckCircle2,
  CircleDot,
  Layers,
  ListFilter,
  MailOpen,
  ShieldAlert,
  Sparkles,
  X,
} from 'lucide-react'
import {
  activityStore,
  ACTIVITY_PRIORITY,
  useActivityStore,
} from '@/lib/activity'
import type { ActivityRecord, ActivityState } from '@/lib/api'
import {
  formatChordForDisplay,
  formatCommandShortcut,
  useKeybindings,
} from '@/lib/keybindings'
import { buildNodes, emptyLabels, nodeName, sessKey, sessName } from '@/lib/kore'
import { paneStore } from '@/lib/pane/store'
import { useRosterCtx } from '@/lib/roster-context'
import { effectiveState } from '@/lib/seen'
import { cn } from '@/lib/utils'
import { ProgramIcon, ProgressPie } from './ProgramIcon'

type GroupMode = 'priority' | 'session'

const STATE_META: Record<
  ActivityState,
  { label: string; color: string; bg: string }
> = {
  blocked: { label: '需要处理', color: 'var(--st-waiting)', bg: 'var(--st-waiting-bg)' },
  error: { label: '异常失败', color: 'var(--st-dead)', bg: 'var(--st-dead-bg)' },
  done: { label: '刚完成', color: 'var(--st-done)', bg: 'var(--st-done-bg)' },
  working: { label: '运行中', color: 'var(--st-busy)', bg: 'var(--st-busy-bg)' },
  idle: { label: '空闲', color: 'var(--st-idle)', bg: 'transparent' },
}

export function ActivityModeDrawer({
  open,
  onOpenChange,
  initialFilter = 'all',
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  initialFilter?: 'all' | 'blocked' | 'done'
}) {
  if (!open) return null
  return (
    <ActivityModeDrawerInner
      onOpenChange={onOpenChange}
      initialFilter={initialFilter}
    />
  )
}

function ActivityModeDrawerInner({
  onOpenChange,
  initialFilter,
}: {
  onOpenChange: (open: boolean) => void
  initialFilter: 'all' | 'blocked' | 'done'
}) {
  const act = useActivityStore()
  useKeybindings()
  const { roster, fetchedAt } = useRosterCtx()
  const [groupMode, setGroupMode] = useState<GroupMode>('priority')
  const [showIdle, setShowIdle] = useState(false)
  const [filter, setFilter] = useState<'all' | 'blocked' | 'done'>(initialFilter)
  const [prevInitialFilter, setPrevInitialFilter] = useState(initialFilter)
  const asideRef = useRef<HTMLElement>(null)

  if (prevInitialFilter !== initialFilter) {
    setPrevInitialFilter(initialFilter)
    setFilter(initialFilter)
  }

  const closeDrawer = useCallback(() => {
    onOpenChange(false)
    window.dispatchEvent(new CustomEvent('kore:restore-terminal-focus'))
  }, [onOpenChange])

  // Auto-focus drawer container on mount and allow Escape dismissal when topmost
  useEffect(() => {
    const raf = requestAnimationFrame(() => asideRef.current?.focus({ preventScroll: true }))
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== 'Escape' || e.metaKey || e.ctrlKey || e.altKey) return
      // Never hijack Escape when a higher Radix Dialog or CommandPalette is open above us
      if (
        document.querySelector(
          '[role="dialog"][data-state="open"], [data-command-palette="true"]',
        )
      ) {
        return
      }
      e.preventDefault()
      e.stopPropagation()
      closeDrawer()
    }
    window.addEventListener('keydown', onKey, true)
    return () => {
      cancelAnimationFrame(raf)
      window.removeEventListener('keydown', onKey, true)
    }
  }, [closeDrawer])

  const prefix = roster?.prefix || 'kore-'
  const labels = roster?.labels || emptyLabels
  const nodes = useMemo(() => buildNodes(roster?.nodes || []), [roster])
  const visible = paneStore.visibleSessionKeys()

  // Merge authoritative OSC 7501 records with live roster session states so every active session
  // across every host appears in Activity Mode even before emitting OSC 7501.
  const mergedRecords = useMemo<ActivityRecord[]>(() => {
    const out: ActivityRecord[] = [...act.records]
    const covered = new Set(act.records.map((r) => r.session_key))

    for (const s of roster?.sessions || []) {
      const sk = sessKey(s)
      if (covered.has(sk)) continue
      const eff = effectiveState(s, visible, fetchedAt)
      let mapped: ActivityState = 'idle'
      if (eff === 'waiting') mapped = 'blocked'
      else if (eff === 'dead') mapped = 'error'
      else if (eff === 'done') mapped = 'done'
      else if (eff === 'busy') mapped = 'working'
      else if (act.unreadSessions.includes(sk)) mapped = 'done'

      out.push({
        session_key: sk,
        node_ip: s.node_ip,
        name: s.name,
        id: 'session',
        state: mapped,
        kind: mapped === 'blocked' ? 'question' : '',
        app: s.command || s.provider || 'shell',
        title: sessName(s, labels, prefix),
        msg: s.state_detail || s.summary || s.title || '',
        priority: ACTIVITY_PRIORITY[mapped],
        updated_at: s.state_since || (fetchedAt ? Math.floor(fetchedAt / 1000) : 0),
      })
    }

    return out
      .filter((r) => {
        if (!showIdle && r.state === 'idle' && !act.unreadSessions.includes(r.session_key)) {
          return false
        }
        if (filter === 'blocked') return r.state === 'blocked' || r.state === 'error'
        if (filter === 'done') return r.state === 'done' || act.unreadSessions.includes(r.session_key)
        return true
      })
      .sort((a, b) => {
        const pa = a.priority ?? ACTIVITY_PRIORITY[a.state] ?? 10
        const pb = b.priority ?? ACTIVITY_PRIORITY[b.state] ?? 10
        if (pa !== pb) return pb - pa
        return (b.updated_at || 0) - (a.updated_at || 0)
      })
  }, [act.records, act.unreadSessions, roster?.sessions, visible, fetchedAt, labels, prefix, showIdle, filter])

  const jumpToRecord = (rec: ActivityRecord) => {
    const s = roster?.sessions?.find((x) => x.node_ip === rec.node_ip && x.name === rec.name)
    activityStore.markRead(rec.session_key)
    paneStore.setMainMode('workbench')
    paneStore.openSession({
      node_ip: rec.node_ip,
      name: rec.name,
      writable: s ? s.writable : true,
      label: s ? sessName(s, labels, prefix) : rec.title || rec.name,
      node: nodeName(rec.node_ip, nodes, labels),
      provider: s?.provider || rec.app,
      runtime: s?.runtime,
      cwd: s?.live_cwd || s?.cwd,
      defaultKind: s?.default_view,
    })
    closeDrawer()
  }

  const groupedByPriority = useMemo(() => {
    const buckets: Record<ActivityState, ActivityRecord[]> = {
      blocked: [],
      error: [],
      done: [],
      working: [],
      idle: [],
    }
    for (const r of mergedRecords) buckets[r.state].push(r)
    return (['blocked', 'error', 'done', 'working', 'idle'] as ActivityState[])
      .filter((st) => buckets[st].length > 0)
      .map((st) => ({ key: st, label: STATE_META[st].label, items: buckets[st] }))
  }, [mergedRecords])

  const groupedBySession = useMemo(() => {
    const map = new Map<string, ActivityRecord[]>()
    for (const r of mergedRecords) {
      const arr = map.get(r.session_key) || []
      arr.push(r)
      map.set(r.session_key, arr)
    }
    return Array.from(map.entries()).map(([sk, items]) => ({
      key: sk,
      label: items[0]?.title || sk,
      items,
    }))
  }, [mergedRecords])

  const groups = groupMode === 'priority' ? groupedByPriority : groupedBySession
  const activityShortcut =
    formatCommandShortcut('activity.toggle') || formatChordForDisplay('mod+.')
  const unreadShortcut =
    formatCommandShortcut('session.mark_unread') || formatChordForDisplay('alt+mod+u')

  return (
    <div
      data-overlay-modal="true"
      className="fixed inset-0 z-[45] flex justify-end bg-black/40 backdrop-blur-[2px]"
      onMouseDown={(e) => {
        if (e.target === e.currentTarget) closeDrawer()
      }}
    >
      <aside
        ref={asideRef}
        tabIndex={-1}
        role="dialog"
        aria-modal="true"
        aria-label="Activity Mode 跨机活动面板"
        className="flex h-full w-[min(380px,calc(100vw-16px))] flex-col border-l border-border/80 bg-popover/98 text-popover-foreground shadow-xl outline-none backdrop-blur-md dark:border-white/[0.09] dark:shadow-2xl"
      >
        {/* Header */}
        <div className="safe-top flex items-center justify-between gap-2 border-b border-border/60 px-4 py-3">
          <div className="flex min-w-0 items-center gap-2">
            <Sparkles className="size-4 shrink-0 text-[var(--claude)]" />
            <span className="truncate text-[14px] font-semibold">Activity Mode</span>
            <kbd className="hidden shrink-0 rounded border border-border/75 bg-foreground/[0.05] px-1.5 py-0.5 font-mono text-[10px] text-muted-foreground sm:inline-block">
              {activityShortcut}
            </kbd>
          </div>
          <div className="flex shrink-0 items-center gap-1">
            <button
              type="button"
              onClick={() => setGroupMode((m) => (m === 'priority' ? 'session' : 'priority'))}
              className="inline-flex h-7 items-center gap-1 rounded-full bg-foreground/[0.06] px-2.5 text-[11.5px] font-medium whitespace-nowrap text-foreground/85 hover:bg-foreground/[0.11]"
            >
              {groupMode === 'priority' ? (
                <>
                  <ListFilter className="size-3" />
                  <span>按优先级</span>
                </>
              ) : (
                <>
                  <Layers className="size-3" />
                  <span>按会话</span>
                </>
              )}
            </button>
            <button
              type="button"
              onClick={closeDrawer}
              aria-label="关闭 Activity Mode"
              className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground flex size-8 items-center justify-center rounded-full sm:size-7"
            >
              <X className="size-4" />
            </button>
          </div>
        </div>

        {/* Filter bar */}
        <div className="flex items-center justify-between gap-2 border-b border-border/50 px-4 py-2 text-xs">
          <div className="inline-flex items-center gap-1 rounded-full bg-foreground/[0.05] p-0.5">
            {(
              [
                { id: 'all', label: '全部' },
                { id: 'blocked', label: '需注意' },
                { id: 'done', label: '已完成' },
              ] as const
            ).map((opt) => (
              <button
                key={opt.id}
                type="button"
                onClick={() => setFilter(opt.id)}
                className={cn(
                  'rounded-full px-2.5 py-0.5 text-[11px] font-medium transition-colors',
                  filter === opt.id
                    ? 'bg-background text-foreground shadow-2xs dark:bg-white/[0.13]'
                    : 'text-muted-foreground hover:text-foreground',
                )}
              >
                {opt.label}
              </button>
            ))}
          </div>
          <label className="flex cursor-pointer items-center gap-1.5 text-[11px] text-muted-foreground select-none">
            <input
              type="checkbox"
              checked={showIdle}
              onChange={(e) => setShowIdle(e.target.checked)}
              className="accent-[var(--claude)]"
            />
            <span>显示空闲</span>
          </label>
        </div>

        {/* List */}
        <div className="scrollbar-sleek safe-bottom min-h-0 flex-1 overflow-y-auto p-3">
          {groups.length === 0 ? (
            <div className="flex flex-col items-center justify-center gap-2 py-16 text-center">
              <CheckCircle2 className="size-7 text-muted-foreground/45" />
              <div className="text-sm font-medium text-foreground/80">一切安静</div>
              <div className="text-xs text-muted-foreground">
                没有需要处理的阻塞、失败或运行中进程
              </div>
            </div>
          ) : (
            <div className="flex flex-col gap-4">
              {groups.map((grp) => (
                <section key={grp.key} className="flex flex-col gap-1.5">
                  <div className="flex items-center justify-between px-1 text-[11px] font-medium tracking-wide text-muted-foreground">
                    <span>{grp.label}</span>
                    <span className="font-mono tabular-nums">{grp.items.length}</span>
                  </div>
                  {grp.items.map((rec) => {
                    const muted = act.mutedSessions.includes(rec.session_key)
                    const unread = act.unreadSessions.includes(rec.session_key)
                    const meta = STATE_META[rec.state]
                    const shouldBounce =
                      act.matrix.animateBlockedTabs &&
                      (rec.state === 'blocked' || rec.state === 'error')
                    const hostLabel = nodeName(rec.node_ip, nodes, labels)

                    return (
                      <div
                        key={`${rec.session_key}:${rec.id}`}
                        className="group flex items-start gap-2 rounded-[12px] border border-border/60 bg-card/70 p-2 transition-colors hover:border-foreground/20 hover:bg-accent/55"
                      >
                        <button
                          type="button"
                          onClick={() => jumpToRecord(rec)}
                          className="flex min-w-0 flex-1 items-start gap-2.5 rounded-[8px] p-0.5 text-left focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
                        >
                          <div className="mt-0.5 flex shrink-0 items-center gap-1.5">
                            <ProgramIcon program={rec.app || rec.name} size="sm" />
                            {typeof rec.progress === 'number' &&
                            (rec.state === 'working' || rec.state === 'blocked') ? (
                              <ProgressPie progress={rec.progress} color={meta.color} />
                            ) : rec.state === 'blocked' ? (
                              <ShieldAlert
                                className={cn(
                                  'size-3.5',
                                  shouldBounce && 'kore-activity-bounce',
                                )}
                                style={{ color: meta.color }}
                              />
                            ) : rec.state === 'error' ? (
                              <AlertCircle
                                className={cn(
                                  'size-3.5',
                                  shouldBounce && 'kore-activity-bounce',
                                )}
                                style={{ color: meta.color }}
                              />
                            ) : (
                              <CircleDot
                                className="size-3.5"
                                style={{ color: meta.color }}
                              />
                            )}
                          </div>

                          <div className="min-w-0 flex-1 overflow-hidden">
                            <div className="flex min-w-0 items-center gap-1.5">
                              <span className="min-w-0 truncate text-[13px] font-medium text-foreground">
                                {rec.title || rec.name}
                              </span>
                              {unread && (
                                <span className="shrink-0 rounded-full bg-[var(--st-done-bg)] px-1.5 py-0.2 text-[10px] font-medium text-[var(--st-done)]">
                                  未读
                                </span>
                              )}
                              {rec.kind && (
                                <span className="shrink-0 rounded-full bg-foreground/[0.06] px-1.5 py-0.2 font-mono text-[10px] text-muted-foreground">
                                  {rec.kind}
                                </span>
                              )}
                              <span className="ml-auto shrink-0 font-mono text-[10.5px] text-muted-foreground/75">
                                {hostLabel}
                              </span>
                            </div>
                            {rec.msg && (
                              <div
                                title={rec.msg}
                                className="mt-1 min-w-0 truncate text-xs text-muted-foreground"
                              >
                                {rec.msg}
                              </div>
                            )}
                          </div>
                        </button>

                        <div className="flex shrink-0 items-center gap-0.5 pt-0.5 opacity-85 transition-opacity group-hover:opacity-100">
                          <button
                            type="button"
                            title={muted ? '取消静音' : '静音此标签'}
                            aria-label={muted ? '取消静音' : '静音此标签'}
                            onClick={() => activityStore.toggleMute(rec.session_key)}
                            className={cn(
                              'flex size-7 items-center justify-center rounded-full transition-colors hover:bg-foreground/[0.1] sm:size-6',
                              muted ? 'text-[var(--warn)]' : 'text-muted-foreground',
                            )}
                          >
                            {muted ? <BellOff className="size-3.5" /> : <Bell className="size-3.5" />}
                          </button>
                          <button
                            type="button"
                            title={unread ? '标为已读' : `标记未读 (${unreadShortcut})`}
                            aria-label={unread ? '标为已读' : '标记未读'}
                            onClick={() => activityStore.toggleUnread(rec.session_key)}
                            className={cn(
                              'flex size-7 items-center justify-center rounded-full transition-colors hover:bg-foreground/[0.1] sm:size-6',
                              unread ? 'text-[var(--st-done)]' : 'text-muted-foreground',
                            )}
                          >
                            <MailOpen className="size-3.5" />
                          </button>
                          {(rec.state === 'done' || rec.state === 'error' || rec.state === 'blocked') && (
                            <button
                              type="button"
                              title="确认并清除"
                              aria-label="确认并清除"
                              onClick={() => activityStore.ackRecord(rec.session_key, rec.id)}
                              className="text-muted-foreground hover:bg-foreground/[0.1] hover:text-foreground flex size-7 items-center justify-center rounded-full transition-colors sm:size-6"
                            >
                              <Check className="size-3.5" />
                            </button>
                          )}
                        </div>
                      </div>
                    )
                  })}
                </section>
              ))}
            </div>
          )}
        </div>
      </aside>
    </div>
  )
}
