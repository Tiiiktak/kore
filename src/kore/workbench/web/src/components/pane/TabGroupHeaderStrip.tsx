import { useRef, useState } from 'react'
import {
  ArrowLeft,
  ChevronDown,
  Columns2,
  FileCode,
  Folder,
  Globe,
  LayoutGrid,
  LayoutPanelLeft,
  Loader2,
  Maximize2,
  Menu,
  MessageSquare,
  Minimize2,
  MoreVertical,
  Plus,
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
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'
import { Hint } from '@/components/Hint'
import { SettingsMenu } from '@/components/SettingsMenu'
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
import { useQuickTerminal } from '@/hooks/useQuickTerminal'
import { emptyLabels } from '@/lib/kore'
import { useRosterCtx } from '@/lib/roster-context'
import { effectiveState, useSeenVersion } from '@/lib/seen'
import { setUi } from '@/lib/ui'
import { cn } from '@/lib/utils'
import { NewTabPopover } from './NewTabPopover'

export interface TabGroupHeaderStripProps {
  group: TabGroup
  tabs: Record<string, PaneTab>
  isFocused: boolean
  groupCount: number
  zoomed: boolean
  mobile?: boolean
  onOpenMobileMenu?: () => void
  mobileHasAlert?: 'waiting' | 'done' | null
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
          <MessageSquare className="size-4 text-[var(--claude)]" />
          {sessionState && (sessionState === 'busy' || sessionState === 'waiting' || sessionState === 'done') && (
            <StatusDot state={sessionState} className="ml-1.5 size-2" />
          )}
        </span>
      )
    case 'terminal':
      return (
        <span className="flex shrink-0 items-center gap-1.5">
          <Terminal className="size-4 text-muted-foreground" />
          {sessionState && <StatusDot state={sessionState} className="size-2" />}
        </span>
      )
    case 'browser':
      return <Globe className="size-4 shrink-0 text-[var(--info)]" />
    case 'files':
      return tab.selectedFile ? (
        <FileCode className="size-4 shrink-0 text-[var(--info)]" />
      ) : (
        <Folder className="size-4 shrink-0 text-[var(--info)]" />
      )
    case 'overview':
      return <LayoutGrid className="size-4 shrink-0 text-[var(--brand)]" />
  }
}

export function TabGroupHeaderStrip({
  group,
  tabs,
  isFocused,
  groupCount,
  zoomed,
  mobile = false,
  onOpenMobileMenu,
  mobileHasAlert = null,
  reserveLeftSpacer = false,
  canSplitRow = true,
  canSplitCol = true,
  onReloadTerminal,
  onTabDragStart,
  onTabDragEnd,
}: TabGroupHeaderStripProps) {
  useSeenVersion()
  const { roster, fetchedAt } = useRosterCtx()
  const quickTerm = useQuickTerminal()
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
            defaultKind: payload.preferredKind,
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

  const openNewSplitTerminal = (split: 'right' | 'down') => {
    void quickTerm.spawn({
      groupId: group.id,
      split,
      contextSession: activeSession,
      nodeIp: activeTab?.kind === 'files' ? activeTab.node_ip : undefined,
      cwd: activeTab?.kind === 'files' ? activeTab.path : undefined,
    })
  }

  const headerBgCls =
    activeTab?.kind === 'chat'
      ? 'bg-chat-canvas'
      : 'bg-[var(--tab-bar,var(--card))]'

  if (mobile) {
    const activeTitle = activeTab ? tabTitle(activeTab, labels, prefix) : '工作台'
    const activeSt = activeTab ? sessionStateOf(activeTab) : undefined

    return (
      <header
        className={cn(
          'safe-top border-border/40 flex min-h-[52px] shrink-0 items-center gap-1.5 border-b px-2 select-none',
          headerBgCls,
        )}
      >
        {/* Antigravity ref: Back arrow straight to Mobile Overview */}
        <button
          type="button"
          onClick={() => paneStore.setMainMode('overview')}
          aria-label="返回会话总览"
          className="text-muted-foreground hover:bg-accent hover:text-foreground relative flex size-9 shrink-0 items-center justify-center rounded-xl transition-colors"
        >
          <ArrowLeft className="size-[19px]" />
          {mobileHasAlert && (
            <span
              className={cn(
                'absolute top-2 right-1.5 size-1.5 rounded-full',
                mobileHasAlert === 'waiting' && 'kore-blink',
              )}
              style={{
                background: mobileHasAlert === 'waiting' ? 'var(--st-waiting)' : 'var(--st-done)',
              }}
              aria-hidden
            />
          )}
        </button>

        {/* Clean session title (dropdown switcher when multiple tabs exist) */}
        <div role="tablist" aria-label="标签页" className="flex min-w-0 flex-1 items-center">
          {validTabIds.length > 1 ? (
            <DropdownMenu>
              <DropdownMenuTrigger asChild>
                <button
                  type="button"
                  className="hover:bg-accent/60 flex h-8 min-w-0 max-w-full items-center gap-1.5 rounded-lg px-1.5 text-left transition-colors"
                >
                  {activeSt && <StatusDot state={activeSt} className="size-2 shrink-0" />}
                  <span className="text-foreground min-w-0 truncate text-[15.5px] font-medium">
                    {activeTitle}
                  </span>
                  <span className="bg-muted text-muted-foreground shrink-0 rounded px-1 font-mono text-[10px] tabular-nums">
                    {validTabIds.length}
                  </span>
                  <ChevronDown className="text-muted-foreground size-3.5 shrink-0" />
                </button>
              </DropdownMenuTrigger>
              <DropdownMenuContent align="start" className="w-60">
                {validTabIds.map((tid) => {
                  const t = tabs[tid]
                  if (!t) return null
                  const tTitle = tabTitle(t, labels, prefix)
                  const isAct = group.activeTabId === tid
                  const tSt = sessionStateOf(t)
                  return (
                    <DropdownMenuItem
                      key={tid}
                      onSelect={() => paneStore.activateTab(group.id, tid)}
                      className={cn('flex items-center justify-between gap-2', isAct && 'bg-accent font-medium')}
                    >
                      <span className="flex min-w-0 items-center gap-2">
                        <TabIcon tab={t} sessionState={tSt} />
                        <span className="truncate">{tTitle}</span>
                      </span>
                      <span
                        role="button"
                        aria-label={`关闭 ${tTitle}`}
                        onClick={(e) => {
                          e.stopPropagation()
                          paneStore.closeTab(group.id, tid)
                        }}
                        className="text-muted-foreground hover:text-foreground flex size-5 shrink-0 items-center justify-center rounded"
                      >
                        <X className="size-3.5" />
                      </span>
                    </DropdownMenuItem>
                  )
                })}
              </DropdownMenuContent>
            </DropdownMenu>
          ) : (
            <div className="flex min-w-0 items-center gap-2 px-1">
              {activeSt && <StatusDot state={activeSt} className="size-2 shrink-0" />}
              <span className="text-foreground min-w-0 truncate text-[15.5px] font-medium">
                {activeTitle}
              </span>
            </div>
          )}
        </div>

        {/* Antigravity ref right icon trio: [⋮ More] [Chat/Terminal toggle] [⚙ Settings Sheet] */}
        <div className="flex shrink-0 items-center gap-0.5">
          <DropdownMenu>
            <DropdownMenuTrigger asChild>
              <button
                type="button"
                aria-label="更多会话操作"
                className="text-muted-foreground hover:bg-accent hover:text-foreground flex size-9 items-center justify-center rounded-xl transition-colors"
              >
                <MoreVertical className="size-[18px]" />
              </button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end" className="w-48">
              <DropdownMenuItem onSelect={() => onOpenMobileMenu?.()}>
                <Menu className="size-4" /> 打开侧边会话栏
              </DropdownMenuItem>
              <DropdownMenuItem onSelect={() => setUi({ newSession: true })}>
                <Plus className="size-4" /> 新建会话
              </DropdownMenuItem>
              {activeTab?.kind === 'terminal' && (
                <>
                  <DropdownMenuSeparator />
                  <DropdownMenuItem onSelect={() => onReloadTerminal?.(activeTab.id)}>
                    <RotateCw className="size-4" /> 重连终端
                  </DropdownMenuItem>
                </>
              )}
              {activeTab && (
                <>
                  <DropdownMenuSeparator />
                  <DropdownMenuItem onSelect={() => paneStore.closeTab(group.id, activeTab.id)}>
                    <X className="size-4" /> 关闭当前标签
                  </DropdownMenuItem>
                </>
              )}
            </DropdownMenuContent>
          </DropdownMenu>

          {canToggleSessionMode && activeTab && (activeTab.kind === 'chat' || activeTab.kind === 'terminal') && (
            <div data-session-mode-switch="" className="inline-flex items-center">
              {activeTab.kind === 'chat' ? (
                <button
                  type="button"
                  aria-label="终端"
                  title="切换到终端"
                  onClick={() => paneStore.setTabMode(activeTab.id, 'terminal')}
                  className="text-muted-foreground hover:bg-accent hover:text-foreground flex size-9 items-center justify-center rounded-xl transition-colors"
                >
                  <Terminal className="size-[18px]" />
                </button>
              ) : (
                <button
                  type="button"
                  aria-label="对话"
                  title="切换到对话"
                  onClick={() => paneStore.setTabMode(activeTab.id, 'chat')}
                  className="text-[var(--claude)] hover:bg-accent flex size-9 items-center justify-center rounded-xl transition-colors"
                >
                  <MessageSquare className="size-[18px]" />
                </button>
              )}
            </div>
          )}

          <SettingsMenu placement="topbar" />
        </div>
      </header>
    )
  }

  return (
    <div
      className={cn(
        'flex h-[var(--chrome-header-h)] shrink-0 items-center gap-1.5 bg-transparent pr-1 transition-[padding-left] duration-150 select-none',
        reserveLeftSpacer ? 'pl-[84px]' : 'pl-1',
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

          const isSingleTab = validTabIds.length === 1
          const tabNode =
            tab.kind === 'chat' || tab.kind === 'terminal'
              ? tab.node || ''
              : tab.kind === 'files'
                ? tab.nodeName || ''
                : ''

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
                  title={tabNode ? `${tabNode} / ${title}` : title}
                  className={cn(
                    'group/tab relative flex h-[28px] shrink-0 cursor-pointer items-center gap-1.5 rounded-[8px] px-2 text-[13px] transition-[color,background-color,opacity] duration-150 select-none focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring',
                    isSingleTab ? 'max-w-[360px]' : 'max-w-[220px]',
                    isActive
                      ? cn(
                          isSingleTab
                            ? 'text-foreground/90 hover:bg-foreground/[0.045] font-medium'
                            : 'bg-[var(--tab-active,var(--onyx-selected))] text-foreground font-medium',
                          !isFocused &&
                            'group-data-[unfocused-split-group]/pane:opacity-65 group-data-[unfocused-split-group]/pane:hover:opacity-100 group-data-[unfocused-split-group]/pane:focus-visible:opacity-100',
                        )
                      : 'text-muted-foreground hover:bg-foreground/[0.05] hover:text-foreground',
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
                  {isSingleTab && tabNode && (
                    <span className="text-muted-foreground/70 hidden shrink-0 items-center gap-1.5 font-normal sm:inline-flex">
                      <span className="max-w-[110px] truncate">{tabNode}</span>
                      <span className="opacity-45">/</span>
                    </span>
                  )}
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
                      'hover:bg-foreground/15 -mr-0.5 flex size-4.5 shrink-0 items-center justify-center rounded-sm transition-opacity',
                      isActive && !isSingleTab
                        ? 'opacity-50 hover:opacity-100'
                        : 'opacity-0 group-hover/tab:opacity-70 hover:!opacity-100 touch:opacity-70',
                    )}
                  >
                    <X className="size-3.5" />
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
            className="agy-onyx-well inline-flex h-[28px] items-center rounded-[8px] p-0.5 text-[12.5px]"
          >
            <button
              type="button"
              aria-pressed={activeTab.kind === 'chat'}
              onClick={() => paneStore.setTabMode(activeTab.id, 'chat')}
              className={cn(
                'inline-flex h-[22px] items-center gap-1.5 rounded-[6px] px-2 transition-colors',
                activeTab.kind === 'chat'
                  ? 'agy-onyx-key text-foreground font-medium'
                  : 'text-muted-foreground hover:text-foreground',
              )}
            >
              <MessageSquare className="size-3.5 text-[var(--claude)]" />
              <span>对话</span>
            </button>
            <button
              type="button"
              aria-pressed={activeTab.kind === 'terminal'}
              onClick={() => paneStore.setTabMode(activeTab.id, 'terminal')}
              className={cn(
                'inline-flex h-[22px] items-center gap-1.5 rounded-[6px] px-2 transition-colors',
                activeTab.kind === 'terminal'
                  ? 'agy-onyx-key text-foreground font-medium'
                  : 'text-muted-foreground hover:text-foreground',
              )}
            >
              <Terminal className="size-3.5" />
              <span>终端</span>
            </button>
          </div>
        )}

        {activeTab?.kind === 'terminal' && (
          <>
            <ShareMenu nodeIp={activeTab.node_ip} name={activeTab.name} />
            <Hint label="重连终端">
              <button
                type="button"
                onClick={() => onReloadTerminal?.(activeTab.id)}
                aria-label="重连终端"
                className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground flex size-7 items-center justify-center rounded-lg transition-colors"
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
                  className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground aria-expanded:bg-foreground/[0.08] flex size-7 items-center justify-center rounded-lg transition-colors"
                >
                  <LayoutPanelLeft className="size-4" />
                </button>
              </DropdownMenuTrigger>
            </Hint>
            <DropdownMenuContent align="end" className="w-44">
              <DropdownMenuItem
                disabled={!canSplitRow || quickTerm.busy}
                onSelect={() => openNewSplitTerminal('right')}
              >
                {quickTerm.busy ? (
                  <Loader2 className="size-4 animate-spin" />
                ) : (
                  <Terminal className="size-4" />
                )}{' '}
                右侧新开终端
              </DropdownMenuItem>
              <DropdownMenuItem
                disabled={!canSplitCol || quickTerm.busy}
                onSelect={() => openNewSplitTerminal('down')}
              >
                <Terminal className="size-4" /> 下方新开终端
              </DropdownMenuItem>
              <DropdownMenuSeparator />
              <DropdownMenuItem
                disabled={!canSplitRow}
                onSelect={() => paneStore.splitGroup(group.id, 'row')}
              >
                <Columns2 className="size-4" /> 向右分屏
              </DropdownMenuItem>
              <DropdownMenuItem
                disabled={!canSplitCol}
                onSelect={() => paneStore.splitGroup(group.id, 'col')}
              >
                <Rows2 className="size-4" /> 向下分屏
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
                  'flex size-7 items-center justify-center rounded-lg transition-colors',
                  zoomed
                    ? 'bg-accent text-foreground'
                    : 'text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground',
                )}
              >
                {zoomed ? <Minimize2 className="size-4" /> : <Maximize2 className="size-4" />}
              </button>
            </Hint>
            <Hint label="关闭面板">
              <button
                type="button"
                onClick={() => paneStore.closeGroup(group.id)}
                aria-label="关闭面板"
                className="text-muted-foreground hover:bg-[var(--bad-bg)] hover:text-[var(--bad)] flex size-7 items-center justify-center rounded-lg transition-colors"
              >
                <X className="size-4" />
              </button>
            </Hint>
          </>
        )}
      </div>
    </div>
  )
}
