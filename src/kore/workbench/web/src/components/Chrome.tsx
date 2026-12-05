import { useMemo, useState } from 'react'
import { ChevronRight, Home, PanelLeft, Plus } from 'lucide-react'
import { SettingsMenu } from '@/components/SettingsMenu'
import { Hint } from '@/components/Hint'
import { StatusDot } from '@/components/StatusDot'
import { WorkspaceTabs } from '@/components/wm/WorkspaceTabs'
import { KORE_SESSION_DRAG_MIME } from '@/components/wm/PaneCard'
import { toggleTabSide } from '@/lib/layout'
import { flipCapture } from '@/lib/wm/flip'
import { BrandMark } from '@/components/BrandMark'
import { useWmVersion, wmStore, type SessionWinPayload } from '@/lib/wm/store'
import { useRosterCtx } from '@/lib/roster-context'
import { effectiveState, markActed, useSeenVersion } from '@/lib/seen'
import { buildNodes, emptyLabels, nodeName, nodeOrder, sessKey, sessName } from '@/lib/kore'
import type { Session } from '@/lib/types'
import { useIsMobile } from '@/hooks/useIsMobile'
import { setUi } from '@/lib/ui'
import { cn } from '@/lib/utils'

function providerDotColor(provider?: string): { color: string; title: string } | null {
  if (!provider || provider === 'shell') return null
  const p = provider.toLowerCase()
  if (p === 'claude') return { color: 'var(--claude)', title: 'Claude' }
  if (p === 'agy' || p === 'antigravity') return { color: 'var(--brand)', title: 'AGY' }
  if (p === 'codex') return { color: 'var(--ok)', title: 'Codex' }
  return { color: 'var(--muted-foreground)', title: provider }
}

// The navigation chrome. Top bar and side rail share one control set and FLIP cleanly when
// toggled. In desktop left-rail mode, adopts Orca's recessed sidebar surface with a live
// machine-grouped Sessions list whose items can be clicked to open or dragged straight onto
// any pane edge to split dynamically.
export function Chrome({ version, orientation }: { version?: string; orientation: 'top' | 'left' }) {
  useWmVersion()
  useSeenVersion()
  const { roster, fetchedAt, refresh } = useRosterCtx()
  const mobile = useIsMobile()
  const left = orientation === 'left'
  const home = wmStore.get().view === 'home'
  const visible = wmStore.visibleSessionKeys()
  const [collapsedNodes, setCollapsedNodes] = useState<Record<string, boolean>>({})

  // via effectiveState so "已处理即消闪" (markActed) also quiets the sidebar alert, not just cards
  const needsYou = !!roster?.sessions?.some((s) => effectiveState(s, visible, fetchedAt) === 'waiting')
  const doneSomewhere = !needsYou && !!roster?.sessions?.some((s) => effectiveState(s, visible, fetchedAt) === 'done')

  const prefix = roster?.prefix || 'kore-'
  const labels = roster?.labels || emptyLabels
  const nodes = useMemo(() => buildNodes(roster?.nodes || []), [roster])

  const groupedSessions = useMemo(() => {
    const list = roster?.sessions || []
    const byNode = new Map<string, Session[]>()
    for (const s of list) {
      let arr = byNode.get(s.node_ip)
      if (!arr) byNode.set(s.node_ip, (arr = []))
      arr.push(s)
    }
    return [...byNode.keys()]
      .sort((a, b) => (nodeOrder(a, nodes) < nodeOrder(b, nodes) ? -1 : 1))
      .map((ip) => ({
        ip,
        label: nodeName(ip, nodes, labels),
        color: nodes[ip]?.color || 'var(--muted-foreground)',
        items: byNode.get(ip)!,
      }))
  }, [roster, nodes, labels])

  const totalSessions = roster?.sessions?.length || 0

  const buildPayload = (s: Session): SessionWinPayload => ({
    node_ip: s.node_ip,
    name: s.name,
    writable: s.writable,
    label: sessName(s, labels, prefix),
    node: nodeName(s.node_ip, nodes, labels),
    view: s.default_view,
    provider: s.provider,
    runtime: s.runtime,
  })

  const openFromSidebar = (s: Session, st: string) => {
    if (st === 'waiting') {
      markActed(sessKey(s))
      refresh()
    }
    const p = buildPayload(s)
    wmStore.openSession({
      ...p,
      writable: s.writable,
    })
  }

  return (
    <nav
      className={cn(
        'absolute top-0 left-0 z-10 flex',
        left
          ? 'bg-[var(--worktree-sidebar)] border-[var(--worktree-sidebar-border)] h-full w-[228px] flex-col gap-1 border-r p-2'
          : 'h-[46px] w-full items-center gap-2 px-2',
      )}
    >
      {/* leading: brand mark flush-left, wordmark, quick actions & layout toggle */}
      <div className={cn('flex shrink-0 items-center gap-1.5', left && 'pr-0.5 pb-1 pl-2')}>
        <BrandMark
          data-flip="nav-logo"
          animate="hover"
          className="size-[18px] shrink-0 text-[var(--claude)] select-none"
        />
        {!mobile && <span data-flip="nav-wordmark" className="text-[15px] font-semibold tracking-tight">kore</span>}
        {left && !mobile && (
          <div className="ml-auto flex items-center gap-0.5">
            <Hint label="新建 session">
              <button
                onClick={() => setUi({ newSession: true })}
                aria-label="新建 session"
                className="text-muted-foreground hover:bg-[var(--worktree-sidebar-accent)] hover:text-foreground flex size-7 shrink-0 items-center justify-center rounded-md transition-colors"
              >
                <Plus className="size-4" />
              </button>
            </Hint>
            <Hint label="标签栏放到顶部">
              <button
                data-flip="nav-toggle"
                onClick={() => {
                  flipCapture()
                  toggleTabSide()
                }}
                aria-label="标签栏放到顶部"
                className="text-muted-foreground hover:bg-[var(--worktree-sidebar-accent)] hover:text-foreground flex size-7 shrink-0 items-center justify-center rounded-md transition-colors"
              >
                <PanelLeft className="size-4" />
              </button>
            </Hint>
          </div>
        )}
        {!left && !mobile && (
          <Hint label="标签栏放到左侧">
            <button
              data-flip="nav-toggle"
              onClick={() => {
                flipCapture()
                toggleTabSide()
              }}
              aria-label="标签栏放到左侧"
              className="text-muted-foreground hover:bg-accent hover:text-foreground flex size-8 shrink-0 items-center justify-center rounded-md"
            >
              <PanelLeft className="size-4" />
            </button>
          </Hint>
        )}
      </div>

      {/* overview / home */}
      <Hint label={left ? '' : '总览'}>
        <button
          data-flip="nav-overview"
          onClick={() => wmStore.setView('home')}
          aria-label="总览"
          className={cn(
            'relative flex shrink-0 items-center gap-2.5 rounded-md text-sm transition-colors',
            left ? 'h-8 w-full px-2.5 text-[13px] font-medium' : 'h-9 w-9 justify-center',
            home
              ? left
                ? 'bg-[var(--worktree-sidebar-accent)] text-foreground'
                : 'bg-accent text-foreground'
              : left
                ? 'text-muted-foreground hover:bg-[var(--worktree-sidebar-accent)] hover:text-foreground'
                : 'text-muted-foreground hover:bg-accent hover:text-foreground',
          )}
        >
          <Home className="size-4 shrink-0" />
          {left && '总览'}
          {needsYou ? (
            <span
              className="kore-blink absolute top-1.5 right-1.5 size-2 rounded-full"
              style={{
                background: 'var(--st-waiting)',
                boxShadow: `0 0 0 2px ${left ? 'var(--worktree-sidebar)' : 'var(--background)'}`,
              }}
              title="有 session 需要你回复"
              aria-label="有 session 需要你回复"
            />
          ) : doneSomewhere ? (
            <span
              className="absolute top-1.5 right-1.5 size-2 rounded-full"
              style={{
                background: 'var(--st-done)',
                boxShadow: `0 0 0 2px ${left ? 'var(--worktree-sidebar)' : 'var(--background)'}`,
              }}
              title="有 session 刚完成，去看看"
              aria-label="有 session 刚完成"
            />
          ) : null}
        </button>
      </Hint>

      {/* Main body: in left-rail mode, scrollable Workspaces + live draggable Sessions list;
          in top-bar / mobile mode, horizontal WorkspaceTabs strip. */}
      {left ? (
        <div className="scrollbar-sleek flex min-h-0 flex-1 flex-col gap-2.5 overflow-y-auto pt-1.5 pr-0.5">
          <div className="flex flex-col gap-0.5">
            <div className="text-muted-foreground/75 px-2.5 pb-0.5 text-[11px] font-medium tracking-wide">
              工作区
            </div>
            <WorkspaceTabs vertical />
          </div>

          <div className="bg-[var(--worktree-sidebar-border)] mx-1.5 h-px shrink-0" />

          <div className="flex flex-col gap-1 pb-2">
            <div className="flex items-center justify-between px-2.5 pb-0.5">
              <div className="flex items-center gap-1.5">
                <span className="text-muted-foreground/75 text-[11px] font-medium tracking-wide">
                  Sessions
                </span>
                <span className="bg-foreground/[0.07] text-muted-foreground rounded-full px-1.5 py-px text-[10px] leading-4 font-medium tabular-nums">
                  {totalSessions}
                </span>
              </div>
              <button
                onClick={() => setUi({ newSession: true })}
                aria-label="新建 session"
                title="新建 session"
                className="text-muted-foreground/75 hover:bg-[var(--worktree-sidebar-accent)] hover:text-foreground flex size-5 items-center justify-center rounded transition-colors"
              >
                <Plus className="size-3.5" />
              </button>
            </div>

            {groupedSessions.length === 0 ? (
              <div className="text-muted-foreground/65 px-2.5 py-2 text-xs">暂无运行中的 session</div>
            ) : (
              groupedSessions.map((group) => {
                const collapsed = !!collapsedNodes[group.ip]
                const showHeader = groupedSessions.length > 1 || group.label !== '本机'
                return (
                  <div key={group.ip} className="flex flex-col">
                    {showHeader && (
                      <button
                        type="button"
                        onClick={() =>
                          setCollapsedNodes((prev) => ({ ...prev, [group.ip]: !prev[group.ip] }))
                        }
                        className="text-muted-foreground hover:text-foreground flex w-full items-center gap-1 rounded px-2 py-1 text-[11px] font-medium transition-colors"
                      >
                        <ChevronRight
                          className={cn(
                            'size-3 shrink-0 transition-transform duration-150',
                            !collapsed && 'rotate-90',
                          )}
                        />
                        <span
                          className="size-1.5 shrink-0 rounded-full"
                          style={{ background: group.color }}
                          aria-hidden
                        />
                        <span className="min-w-0 flex-1 truncate text-left">{group.label}</span>
                        <span className="text-muted-foreground/60 tabular-nums">{group.items.length}</span>
                      </button>
                    )}

                    {!collapsed && (
                      <div className="flex flex-col gap-0.5">
                        {group.items.map((s) => {
                          const key = sessKey(s)
                          const st = effectiveState(s, visible, fetchedAt)
                          const onScreen = visible.has(key)
                          const pDot = providerDotColor(s.provider)
                          const displayName = sessName(s, labels, prefix)
                          return (
                            <button
                              key={key}
                              type="button"
                              draggable
                              onDragStart={(e) => {
                                e.dataTransfer.setData(
                                  KORE_SESSION_DRAG_MIME,
                                  JSON.stringify(buildPayload(s)),
                                )
                                e.dataTransfer.effectAllowed = 'copyMove'
                              }}
                              onClick={() => openFromSidebar(s, st)}
                              title={`${displayName} · 点击打开 · 拖拽到右侧可分屏`}
                              className={cn(
                                'group/sess flex h-7 w-full items-center gap-2 rounded-md px-2.5 text-left text-[12.5px] transition-colors',
                                onScreen
                                  ? 'bg-[var(--worktree-sidebar-accent)] text-foreground font-medium'
                                  : 'text-muted-foreground hover:bg-[var(--worktree-sidebar-accent)]/75 hover:text-foreground',
                              )}
                            >
                              <StatusDot state={st} />
                              <span className="min-w-0 flex-1 truncate">{displayName}</span>
                              {pDot && (
                                <span
                                  className="size-1.5 shrink-0 rounded-full opacity-75 group-hover/sess:opacity-100"
                                  style={{ background: pDot.color }}
                                  title={pDot.title}
                                  aria-hidden
                                />
                              )}
                            </button>
                          )
                        })}
                      </div>
                    )}
                  </div>
                )
              })
            )}
          </div>
        </div>
      ) : (
        <WorkspaceTabs vertical={false} trailing={mobile ? <SettingsMenu /> : undefined} />
      )}

      {/* trailing: version + settings (desktop only) */}
      {!mobile &&
        (left ? (
          <div className="border-[var(--worktree-sidebar-border)] flex shrink-0 items-center justify-between border-t pt-1.5 pr-0.5 pl-2">
            {version ? <VersionLabel version={version} /> : <span />}
            <span data-flip="nav-settings" className="inline-flex">
              <SettingsMenu />
            </span>
          </div>
        ) : (
          <>
            {version && <VersionLabel version={version} className="mr-1" />}
            <span data-flip="nav-settings" className="inline-flex">
              <SettingsMenu />
            </span>
          </>
        ))}
    </nav>
  )
}

// The installed build; click → 版本与升级.
function VersionLabel({ version, className }: { version: string; className?: string }) {
  return (
    <button
      data-flip="nav-version"
      onClick={() => setUi({ system: true })}
      className={cn('text-muted-foreground hover:text-foreground hover:bg-accent rounded px-1 text-xs tabular-nums', className)}
    >
      {version}
    </button>
  )
}
