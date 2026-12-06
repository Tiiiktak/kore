import { useRef, useState } from 'react'
import {
  Columns2,
  FileCode,
  Folder,
  Globe,
  LayoutGrid,
  LayoutPanelLeft,
  Maximize2,
  MessageSquare,
  Minimize2,
  RotateCw,
  Rows2,
  Terminal,
  X,
} from 'lucide-react'
import {
  ContextMenu,
  ContextMenuContent,
  ContextMenuItem,
  ContextMenuSeparator,
  ContextMenuTrigger,
} from '@/components/ui/context-menu'
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'
import { Hint } from '@/components/Hint'
import { StatusDot } from '@/components/StatusDot'
import { ShareMenu } from '@/components/wm/ShareMenu'
import {
  KORE_SESSION_MIME,
  KORE_TAB_MIME,
  type SessionDragPayload,
  type TabDragPayload,
} from '@/lib/pane/dnd'
import { paneStore, tabTitle } from '@/lib/pane/store'
import type { PaneTab, TabGroup } from '@/lib/pane/types'
import { emptyLabels } from '@/lib/kore'
import { useRosterCtx } from '@/lib/roster-context'
import { effectiveState, useSeenVersion } from '@/lib/seen'
import { cn } from '@/lib/utils'
import { NewTabPopover } from './NewTabPopover'

export interface TabGroupHeaderStripProps {
  group: TabGroup
  tabs: Record<string, PaneTab>
  isFocused: boolean
  groupCount: number
  zoomed: boolean
  mobile?: boolean
  reserveLeftSpacer?: boolean
  canSplitRow?: boolean
  canSplitCol?: boolean
  onReloadTerminal?: (tabId: string) => void
  onTabDragStart?: (payload: TabDragPayload) => void
  onTabDragEnd?: () => void
}

function TabIcon({
  tab,
  sessionState,
}: {
  tab: PaneTab
  sessionState?: string
}) {
  switch (tab.kind) {
    case 'chat':
      return (
        <span className="relative flex shrink-0 items-center">
          <MessageSquare className="size-3.5 text-[var(--claude)]" />
          {sessionState && (sessionState === 'busy' || sessionState === 'waiting' || sessionState === 'done') && (
            <StatusDot state={sessionState} className="ml-1 size-1.5" />
          )}
        </span>
      )
    case 'terminal':
      return (
        <span className="flex shrink-0 items-center gap-1">
          <Terminal className="size-3.5 text-muted-foreground" />
          {sessionState && <StatusDot state={sessionState} className="size-1.5" />}
        </span>
      )
    case 'browser':
      return <Globe className="size-3.5 shrink-0 text-[var(--info)]" />
    case 'files':
      return tab.selectedFile ? (
        <FileCode className="size-3.5 shrink-0 text-[var(--info)]" />
      ) : (
        <Folder className="size-3.5 shrink-0 text-[var(--info)]" />
      )
    case 'overview':
      return <LayoutGrid className="size-3.5 shrink-0 text-[var(--brand)]" />
  }
}

export function TabGroupHeaderStrip({
  group,
  tabs,
  isFocused,
  groupCount,
  zoomed,
  mobile = false,
  reserveLeftSpacer = false,
  canSplitRow = true,
  canSplitCol = true,
  onReloadTerminal,
  onTabDragStart,
  onTabDragEnd,
}: TabGroupHeaderStripProps) {
  useSeenVersion()
  const { roster, fetchedAt } = useRosterCtx()
  const [dropHint, setDropHint] = useState<{ index: number; side: 'before' | 'after' } | null>(null)
  const tabRefs = useRef<Map<string, HTMLDivElement>>(new Map())

  const validTabIds = group.tabIds.filter((id) => Boolean(tabs[id]))
  const rovingTabId =
    group.activeTabId && tabs[group.activeTabId] ? group.activeTabId : (validTabIds[0] ?? null)

  const handleTablistKeyDown = (e: React.KeyboardEvent<HTMLDivElement>) => {
    if (e.altKey || e.ctrlKey || e.metaKey || e.shiftKey) return
    if (
      e.key !== 'ArrowLeft' &&
      e.key !== 'ArrowRight' &&
      e.key !== 'Home' &&
      e.key !== 'End'
    ) {
      return
    }
    const target = e.target as HTMLElement | null
    const tabEl = target?.closest<HTMLElement>('[role="tab"][data-tab-id]')
    if (!tabEl || validTabIds.length === 0) return

    const currentId = tabEl.dataset.tabId
    const curIdx = currentId ? validTabIds.indexOf(currentId) : -1
    if (curIdx < 0) return

    let nextIdx = curIdx
    if (e.key === 'ArrowRight') {
      nextIdx = (curIdx + 1) % validTabIds.length
    } else if (e.key === 'ArrowLeft') {
      nextIdx = (curIdx - 1 + validTabIds.length) % validTabIds.length
    } else if (e.key === 'Home') {
      nextIdx = 0
    } else if (e.key === 'End') {
      nextIdx = validTabIds.length - 1
    }

    e.preventDefault()
    const nextTabId = validTabIds[nextIdx]
    if (!nextTabId) return
    paneStore.activateTab(group.id, nextTabId)
    const nextEl = tabRefs.current.get(nextTabId)
    if (nextEl) {
      nextEl.focus()
      nextEl.scrollIntoView({ block: 'nearest', inline: 'nearest' })
    }
  }

  const prefix = roster?.prefix || 'kore-'
  const labels = roster?.labels || emptyLabels
  const visible = paneStore.visibleSessionKeys()

  const activeTab = group.activeTabId ? tabs[group.activeTabId] ?? null : null
  const activeSession =
    activeTab && (activeTab.kind === 'chat' || activeTab.kind === 'terminal')
      ? roster?.sessions?.find((s) => s.node_ip === activeTab.node_ip && s.name === activeTab.name)
      : undefined
  const activeRuntime =
    activeSession?.runtime ||
    (activeTab && (activeTab.kind === 'chat' || activeTab.kind === 'terminal')
      ? activeTab.runtime
      : undefined)
  const activeProvider =
    activeSession?.provider ||
    (activeTab && (activeTab.kind === 'chat' || activeTab.kind === 'terminal')
      ? activeTab.provider
      : undefined)
  const isStructured = activeRuntime === 'structured'
  const canToggleSessionMode =
    !!activeTab &&
    (activeTab.kind === 'chat' || activeTab.kind === 'terminal') &&
    !isStructured &&
    activeProvider !== 'shell'

  const sessionStateOf = (tab: PaneTab): string | undefined => {
    if (tab.kind !== 'chat' && tab.kind !== 'terminal') return undefined
    const s = roster?.sessions?.find((x) => x.node_ip === tab.node_ip && x.name === tab.name)
    return s ? effectiveState(s, visible, fetchedAt) : undefined
  }

  const handleTabDrop = (e: React.DragEvent, targetIndex: number, side: 'before' | 'after') => {
    const types = Array.from(e.dataTransfer.types || [])
    const hasTab = types.includes(KORE_TAB_MIME)
    const hasSession = !hasTab && types.includes(KORE_SESSION_MIME)
    if (!hasTab && !hasSession) return

    e.preventDefault()
    e.stopPropagation()
    setDropHint(null)

    const insertIdx = side === 'before' ? targetIndex : targetIndex + 1

    if (hasTab) {
      const raw = e.dataTransfer.getData(KORE_TAB_MIME)
      if (!raw) return
      try {
        const payload = JSON.parse(raw) as TabDragPayload
        if (!payload?.tabId || !payload?.fromGroupId) return
        if (payload.fromGroupId === group.id) {
          const fromIdx = group.tabIds.indexOf(payload.tabId)
          if (fromIdx < 0) return
          const toIdx = insertIdx > fromIdx ? insertIdx - 1 : insertIdx
          paneStore.reorderTab(group.id, payload.tabId, toIdx)
        } else {
          paneStore.moveTab(payload.tabId, payload.fromGroupId, group.id, 'center', insertIdx)
        }
      } catch {
        /* ignore malformed payload */
      }
      return
    }

    if (hasSession) {
      const raw = e.dataTransfer.getData(KORE_SESSION_MIME)
      if (!raw) return
      try {
        const payload = JSON.parse(raw) as SessionDragPayload
        if (!payload?.node_ip || !payload?.name) return
        paneStore.openSession(
          {
            node_ip: payload.node_ip,
            name: payload.name,
            writable: payload.writable,
            label: payload.label,
            node: payload.node,
            provider: payload.provider,
            runtime: payload.runtime,
            kind: payload.preferredKind,
          },
          { groupId: group.id },
        )
      } catch {
        /* ignore malformed payload */
      }
    }
  }

  const handleStripDrop = (e: React.DragEvent) => {
    const types = Array.from(e.dataTransfer.types || [])
    if (!types.includes(KORE_TAB_MIME) && !types.includes(KORE_SESSION_MIME)) return
    handleTabDrop(e, Math.max(0, group.tabIds.length - 1), 'after')
  }

  const openSiblingMode = (kind: 'chat' | 'terminal', split?: 'right' | 'down') => {
    if (!activeTab || (activeTab.kind !== 'chat' && activeTab.kind !== 'terminal')) return
    paneStore.openSession(
      {
        node_ip: activeTab.node_ip,
        name: activeTab.name,
        writable: activeSession ? activeSession.writable : activeTab.writable,
        label: activeTab.label,
        node: activeTab.node,
        provider: activeSession?.provider || activeTab.provider,
        runtime: activeRuntime,
        kind,
      },
      { groupId: group.id, split },
    )
  }

  return (
    <div
      className={cn(
        'border-border/60 bg-[var(--tab-bar,var(--card))] flex h-[var(--chrome-header-h)] shrink-0 items-center gap-1 border-b pr-1.5 transition-[padding-left] duration-150 select-none',
        reserveLeftSpacer ? 'pl-[84px]' : 'pl-1.5',
      )}
      onDragOver={(e) => {
        const types = Array.from(e.dataTransfer.types || [])
        if (types.includes(KORE_TAB_MIME) || types.includes(KORE_SESSION_MIME)) {
          e.preventDefault()
          e.dataTransfer.dropEffect = types.includes(KORE_TAB_MIME) ? 'move' : 'copy'
        }
      }}
      onDragLeave={(e) => {
        if (!e.currentTarget.contains(e.relatedTarget as Node | null)) {
          setDropHint(null)
        }
      }}
      onDrop={handleStripDrop}
    >
      {/* Scrollable pill tabs + inline `+` button */}
      <div
        role="tablist"
        aria-label="标签页"
        onKeyDown={handleTablistKeyDown}
        className="flex min-w-0 flex-1 items-center gap-1 overflow-x-auto [scrollbar-width:none]"
      >
        {group.tabIds.map((tabId, idx) => {
          const tab = tabs[tabId]
          if (!tab) return null
          const isActive = group.activeTabId === tabId
          const isRovingTarget = tabId === rovingTabId
          const title = tabTitle(tab, labels, prefix)
          const st = sessionStateOf(tab)
          const showBefore = dropHint?.index === idx && dropHint.side === 'before'
          const showAfter = dropHint?.index === idx && dropHint.side === 'after'

          return (
            <ContextMenu key={tabId}>
              <ContextMenuTrigger asChild>
                <div
                  ref={(el) => {
                    if (el) tabRefs.current.set(tabId, el)
                    else tabRefs.current.delete(tabId)
                  }}
                  role="tab"
                  data-tab-id={tabId}
                  aria-selected={isActive}
                  tabIndex={isRovingTarget ? 0 : -1}
                  draggable={!mobile}
                  onClick={() => paneStore.activateTab(group.id, tabId)}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter' || e.key === ' ') {
                      e.preventDefault()
                      paneStore.activateTab(group.id, tabId)
                    }
                  }}
                  onMouseDown={(e) => {
                    // Prevent autoscroll on middle-click
                    if (e.button === 1) e.preventDefault()
                  }}
                  onAuxClick={(e) => {
                    if (e.button === 1) {
                      e.preventDefault()
                      e.stopPropagation()
                      paneStore.closeTab(group.id, tabId)
                    }
                  }}
                  onDragStart={(e) => {
                    const payload: TabDragPayload = { tabId, fromGroupId: group.id }
                    e.dataTransfer.setData(KORE_TAB_MIME, JSON.stringify(payload))
                    e.dataTransfer.effectAllowed = 'move'
                    onTabDragStart?.(payload)
                  }}
                  onDragEnd={() => {
                    setDropHint(null)
                    onTabDragEnd?.()
                  }}
                  onDragOver={(e) => {
                    const types = Array.from(e.dataTransfer.types || [])
                    if (!types.includes(KORE_TAB_MIME) && !types.includes(KORE_SESSION_MIME)) return
                    e.preventDefault()
                    e.stopPropagation()
                    e.dataTransfer.dropEffect = types.includes(KORE_TAB_MIME) ? 'move' : 'copy'
                    const rect = e.currentTarget.getBoundingClientRect()
                    const side: 'before' | 'after' =
                      e.clientX < rect.left + rect.width / 2 ? 'before' : 'after'
                    setDropHint((prev) =>
                      prev && prev.index === idx && prev.side === side ? prev : { index: idx, side },
                    )
                  }}
                  onDrop={(e) => {
                    const rect = e.currentTarget.getBoundingClientRect()
                    const side: 'before' | 'after' =
                      e.clientX < rect.left + rect.width / 2 ? 'before' : 'after'
                    handleTabDrop(e, idx, side)
                  }}
                  title={title}
                  className={cn(
                    'group/tab relative flex h-[26px] max-w-[190px] shrink-0 cursor-pointer items-center gap-1.5 rounded-md px-2 text-[12px] transition-[color,background-color,opacity] duration-150 select-none focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring',
                    isActive
                      ? cn(
                          'bg-[var(--tab-active,var(--accent))] text-foreground font-medium',
                          isFocused
                            ? 'shadow-2xs'
                            : 'shadow-none group-data-[unfocused-split-group]/pane:opacity-65 group-data-[unfocused-split-group]/pane:hover:opacity-100 group-data-[unfocused-split-group]/pane:focus-visible:opacity-100',
                        )
                      : 'text-muted-foreground hover:bg-muted/60 hover:text-foreground',
                  )}
                >
                  {showBefore && (
                    <span
                      aria-hidden="true"
                      className="pointer-events-none absolute top-1 bottom-1 -left-0.5 w-[2px] rounded-full bg-[var(--info)]"
                    />
                  )}
                  {showAfter && (
                    <span
                      aria-hidden="true"
                      className="pointer-events-none absolute top-1 -right-0.5 bottom-1 w-[2px] rounded-full bg-[var(--info)]"
                    />
                  )}
                  <TabIcon tab={tab} sessionState={st} />
                  <span className="min-w-0 truncate">{title}</span>
                  <button
                    type="button"
                    tabIndex={-1}
                    aria-label={`关闭 ${title}`}
                    onClick={(e) => {
                      e.stopPropagation()
                      paneStore.closeTab(group.id, tabId)
                    }}
                    className={cn(
                      'hover:bg-foreground/15 -mr-0.5 flex size-4 shrink-0 items-center justify-center rounded-sm transition-opacity',
                      isActive
                        ? 'opacity-65 hover:opacity-100'
                        : 'opacity-0 group-hover/tab:opacity-70 hover:!opacity-100 touch:opacity-70',
                    )}
                  >
                    <X className="size-3" />
                  </button>
                </div>
              </ContextMenuTrigger>
              <ContextMenuContent className="w-44">
                <ContextMenuItem onSelect={() => paneStore.closeTab(group.id, tabId)}>
                  <X className="size-3.5" /> 关闭标签
                </ContextMenuItem>
                <ContextMenuItem
                  disabled={group.tabIds.length <= 1}
                  onSelect={() => paneStore.closeOtherTabs(group.id, tabId)}
                >
                  关闭其他标签
                </ContextMenuItem>
                <ContextMenuSeparator />
                <ContextMenuItem
                  disabled={group.tabIds.length <= 1}
                  onSelect={() => paneStore.moveTab(tabId, group.id, group.id, 'right')}
                >
                  <Columns2 className="size-3.5" /> 向右分屏移动
                </ContextMenuItem>
                <ContextMenuItem
                  disabled={group.tabIds.length <= 1}
                  onSelect={() => paneStore.moveTab(tabId, group.id, group.id, 'bottom')}
                >
                  <Rows2 className="size-3.5" /> 向下分屏移动
                </ContextMenuItem>
              </ContextMenuContent>
            </ContextMenu>
          )
        })}

        <NewTabPopover groupId={group.id} activeTab={activeTab} />
      </div>

      {/* Right-side compact pane actions */}
      <div className="flex shrink-0 items-center gap-1 transition-opacity duration-150 group-data-[unfocused-split-group]/pane:opacity-55 group-data-[unfocused-split-group]/pane:hover:opacity-100 group-data-[unfocused-split-group]/pane:focus-within:opacity-100">
        {/* Unified in-place Chat | Terminal switcher (same session space, never opens a duplicate tab) */}
        {canToggleSessionMode && activeTab && (activeTab.kind === 'chat' || activeTab.kind === 'terminal') && (
          <div
            role="group"
            aria-label="切换对话或终端视图"
            data-session-mode-switch=""
            className="bg-muted/70 border-border/60 inline-flex h-[24px] items-center rounded-md border p-0.5 text-[11px]"
          >
            <button
              type="button"
              aria-pressed={activeTab.kind === 'chat'}
              onClick={() => paneStore.setTabMode(activeTab.id, 'chat')}
              className={cn(
                'inline-flex h-[18px] items-center gap-1 rounded-[4px] px-2 transition-colors',
                activeTab.kind === 'chat'
                  ? 'bg-[var(--segment-active)] border border-[var(--segment-active-border)] text-foreground font-medium shadow-2xs'
                  : 'border border-transparent text-muted-foreground hover:text-foreground',
              )}
            >
              <MessageSquare className="size-3 text-[var(--claude)]" />
              <span>对话</span>
            </button>
            <button
              type="button"
              aria-pressed={activeTab.kind === 'terminal'}
              onClick={() => paneStore.setTabMode(activeTab.id, 'terminal')}
              className={cn(
                'inline-flex h-[18px] items-center gap-1 rounded-[4px] px-2 transition-colors',
                activeTab.kind === 'terminal'
                  ? 'bg-[var(--segment-active)] border border-[var(--segment-active-border)] text-foreground font-medium shadow-2xs'
                  : 'border border-transparent text-muted-foreground hover:text-foreground',
              )}
            >
              <Terminal className="size-3" />
              <span>终端</span>
            </button>
          </div>
        )}

        {activeTab?.kind === 'chat' && !isStructured && !mobile && (
          <Hint label="右侧并排打开终端">
            <button
              type="button"
              disabled={!canSplitRow}
              onClick={() => openSiblingMode('terminal', 'right')}
              aria-label="右侧并排打开终端"
              className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground flex size-6 items-center justify-center rounded-md transition-colors disabled:pointer-events-none disabled:opacity-40"
            >
              <Columns2 className="size-3.5" />
            </button>
          </Hint>
        )}

        {activeTab?.kind === 'terminal' && (
          <>
            <ShareMenu nodeIp={activeTab.node_ip} name={activeTab.name} />
            <Hint label="重连终端">
              <button
                type="button"
                onClick={() => onReloadTerminal?.(activeTab.id)}
                aria-label="重连终端"
                className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground flex size-6 items-center justify-center rounded-md transition-colors"
              >
                <RotateCw className="size-3.5" />
              </button>
            </Hint>
          </>
        )}

        {!mobile && (
          <DropdownMenu>
            <Hint label="分屏">
              <DropdownMenuTrigger asChild>
                <button
                  type="button"
                  aria-label="分屏"
                  className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground aria-expanded:bg-foreground/[0.08] flex size-6 items-center justify-center rounded-md transition-colors"
                >
                  <LayoutPanelLeft className="size-3.5" />
                </button>
              </DropdownMenuTrigger>
            </Hint>
            <DropdownMenuContent align="end" className="w-36">
              <DropdownMenuItem
                disabled={!canSplitRow}
                onSelect={() => paneStore.splitGroup(group.id, 'row')}
              >
                <Columns2 className="size-3.5" /> 向右分屏
              </DropdownMenuItem>
              <DropdownMenuItem
                disabled={!canSplitCol}
                onSelect={() => paneStore.splitGroup(group.id, 'col')}
              >
                <Rows2 className="size-3.5" /> 向下分屏
              </DropdownMenuItem>
            </DropdownMenuContent>
          </DropdownMenu>
        )}

        {!mobile && groupCount > 1 && (
          <>
            <Hint label={zoomed ? '还原分屏' : '最大化面板'}>
              <button
                type="button"
                onClick={() => paneStore.toggleZoom(group.id)}
                aria-label={zoomed ? '还原分屏' : '最大化面板'}
                className={cn(
                  'flex size-6 items-center justify-center rounded-md transition-colors',
                  zoomed
                    ? 'bg-accent text-foreground'
                    : 'text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground',
                )}
              >
                {zoomed ? <Minimize2 className="size-3.5" /> : <Maximize2 className="size-3.5" />}
              </button>
            </Hint>
            <Hint label="关闭面板">
              <button
                type="button"
                onClick={() => paneStore.closeGroup(group.id)}
                aria-label="关闭面板"
                className="text-muted-foreground hover:bg-[var(--bad-bg)] hover:text-[var(--bad)] flex size-6 items-center justify-center rounded-md transition-colors"
              >
                <X className="size-3.5" />
              </button>
            </Hint>
          </>
        )}
      </div>
    </div>
  )
}
