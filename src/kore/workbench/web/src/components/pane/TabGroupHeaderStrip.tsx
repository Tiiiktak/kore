import { useState } from 'react'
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
  canSplitRow = true,
  canSplitCol = true,
  onReloadTerminal,
  onTabDragStart,
  onTabDragEnd,
}: TabGroupHeaderStripProps) {
  useSeenVersion()
  const { roster, fetchedAt } = useRosterCtx()
  const [dropHint, setDropHint] = useState<{ index: number; side: 'before' | 'after' } | null>(null)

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
  const isStructured = activeRuntime === 'structured'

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
      className="border-border/60 bg-[var(--tab-bar,var(--card))] flex h-[36px] shrink-0 items-center gap-1 border-b px-1.5 select-none"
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
      <div className="flex min-w-0 flex-1 items-center gap-1 overflow-x-auto [scrollbar-width:none]">
        {group.tabIds.map((tabId, idx) => {
          const tab = tabs[tabId]
          if (!tab) return null
          const isActive = group.activeTabId === tabId
          const title = tabTitle(tab, labels, prefix)
          const st = sessionStateOf(tab)
          const showBefore = dropHint?.index === idx && dropHint.side === 'before'
          const showAfter = dropHint?.index === idx && dropHint.side === 'after'

          return (
            <ContextMenu key={tabId}>
              <ContextMenuTrigger asChild>
                <div
                  role="tab"
                  aria-selected={isActive}
                  tabIndex={0}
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
                    'group/tab relative flex h-[26px] max-w-[190px] shrink-0 cursor-pointer items-center gap-1.5 rounded-md px-2 text-[12px] transition-colors select-none',
                    isActive && isFocused
                      ? 'bg-[var(--tab-active,var(--accent))] text-foreground font-medium shadow-2xs'
                      : isActive
                        ? 'bg-muted/70 text-foreground/85'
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
      <div className="flex shrink-0 items-center gap-0.5">
        {activeTab?.kind === 'chat' && !isStructured && (
          <>
            <Hint label="切换到/打开终端标签">
              <button
                type="button"
                onClick={() => openSiblingMode('terminal')}
                aria-label="切换到/打开终端标签"
                className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground flex size-6 items-center justify-center rounded-md transition-colors"
              >
                <Terminal className="size-3.5" />
              </button>
            </Hint>
            {!mobile && (
              <Hint label="并排打开终端">
                <button
                  type="button"
                  disabled={!canSplitRow}
                  onClick={() => openSiblingMode('terminal', 'right')}
                  aria-label="并排打开终端"
                  className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground flex size-6 items-center justify-center rounded-md transition-colors disabled:pointer-events-none disabled:opacity-40"
                >
                  <Columns2 className="size-3.5" />
                </button>
              </Hint>
            )}
          </>
        )}

        {activeTab?.kind === 'terminal' && (
          <>
            <Hint label="打开对话标签">
              <button
                type="button"
                onClick={() => openSiblingMode('chat')}
                aria-label="打开对话标签"
                className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground flex size-6 items-center justify-center rounded-md transition-colors"
              >
                <MessageSquare className="size-3.5 text-[var(--claude)]" />
              </button>
            </Hint>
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
