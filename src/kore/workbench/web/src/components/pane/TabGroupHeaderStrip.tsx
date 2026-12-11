import {
  ArrowLeft,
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
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'
import { Hint } from '@/components/Hint'
import { SettingsMenu } from '@/components/SettingsMenu'
import { StatusDot } from '@/components/StatusDot'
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
import { openNewSessionDialog } from '@/lib/ui'
import { cn } from '@/lib/utils'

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

function PaneIcon({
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
          {sessionState &&
            (sessionState === 'busy' || sessionState === 'waiting' || sessionState === 'done') && (
              <StatusDot state={sessionState} className="ml-1.5 size-2" />
            )}
        </span>
      )
    case 'terminal':
      return (
        <span className="flex shrink-0 items-center gap-1.5">
          <Terminal className="size-4 text-muted-foreground" />
          {sessionState && !tab.ephemeral && <StatusDot state={sessionState} className="size-2" />}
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
    activeProvider !== 'shell' &&
    !(activeTab.kind === 'terminal' && activeTab.ephemeral)

  const sessionStateOf = (tab: PaneTab): string | undefined => {
    if (tab.kind !== 'chat' && tab.kind !== 'terminal') return undefined
    const s = roster?.sessions?.find((x) => x.node_ip === tab.node_ip && x.name === tab.name)
    return s ? effectiveState(s, visible, fetchedAt) : undefined
  }

  const handleHeaderDrop = (e: React.DragEvent) => {
    const types = Array.from(e.dataTransfer.types || [])
    const hasTab = types.includes(KORE_TAB_MIME)
    const hasSession = !hasTab && types.includes(KORE_SESSION_MIME)
    if (!hasTab && !hasSession) return
    e.preventDefault()
    e.stopPropagation()

    if (hasTab) {
      const raw = e.dataTransfer.getData(KORE_TAB_MIME)
      if (!raw) return
      try {
        const payload = JSON.parse(raw) as TabDragPayload
        if (!payload?.tabId || !payload?.fromGroupId || payload.fromGroupId === group.id) return
        paneStore.moveTab(payload.tabId, payload.fromGroupId, group.id, 'center')
      } catch {
        /* ignore */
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
        /* ignore */
      }
    }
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

  const activeTitle = activeTab ? tabTitle(activeTab, labels, prefix) : '空工作面板'
  const activeSt = activeTab ? sessionStateOf(activeTab) : undefined
  const activeNode =
    activeTab && (activeTab.kind === 'chat' || activeTab.kind === 'terminal')
      ? activeTab.node || ''
      : activeTab && activeTab.kind === 'files'
        ? activeTab.nodeName || ''
        : ''

  if (mobile) {
    const mobileHeaderBgCls =
      activeTab?.kind === 'chat' ? 'bg-chat-canvas' : 'bg-[var(--tab-bar,var(--card))]'

    return (
      <header
        data-pane-header=""
        className={cn(
          'safe-top border-border/40 flex min-h-[52px] shrink-0 items-center gap-1.5 border-b px-2 select-none',
          mobileHeaderBgCls,
        )}
      >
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

        <div className="flex min-w-0 flex-1 items-center gap-2 px-1">
          {activeSt && <StatusDot state={activeSt} className="size-2 shrink-0" />}
          <span className="text-foreground min-w-0 truncate text-[15.5px] font-medium">
            {activeTitle}
          </span>
        </div>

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
                <Menu className="size-4" /> 打开工作区侧栏
              </DropdownMenuItem>
              <DropdownMenuItem onSelect={() => openNewSessionDialog()}>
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
                  <DropdownMenuItem onSelect={() => paneStore.closeGroup(group.id)}>
                    <X className="size-4" /> 关闭当前面板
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

  // Desktop: Minimalist tabless 40px Antigravity pane header (breadcrumb on left, split/layout on right)
  return (
    <div
      data-pane-header=""
      className={cn(
        'flex h-[var(--chrome-header-h)] shrink-0 items-center justify-between gap-2 bg-transparent pr-1 transition-[padding-left] duration-150 select-none',
        reserveLeftSpacer ? 'pl-[84px]' : 'pl-1.5',
      )}
      onDragOver={(e) => {
        const types = Array.from(e.dataTransfer.types || [])
        if (types.includes(KORE_TAB_MIME) || types.includes(KORE_SESSION_MIME)) {
          e.preventDefault()
          e.dataTransfer.dropEffect = types.includes(KORE_TAB_MIME) ? 'move' : 'copy'
        }
      }}
      onDrop={handleHeaderDrop}
    >
      {/* Left: clean draggable pane breadcrumb (no browser tab strip!) */}
      <div
        draggable={Boolean(activeTab) && groupCount > 1}
        onDragStart={(e) => {
          if (!activeTab) return
          const payload: TabDragPayload = { tabId: activeTab.id, fromGroupId: group.id }
          e.dataTransfer.setData(KORE_TAB_MIME, JSON.stringify(payload))
          e.dataTransfer.effectAllowed = 'move'
          onTabDragStart?.(payload)
        }}
        onDragEnd={() => onTabDragEnd?.()}
        title={activeNode ? `${activeNode} / ${activeTitle}` : activeTitle}
        className={cn(
          'flex min-w-0 items-center gap-2 rounded-lg px-1.5 py-1 text-[13px] transition-opacity duration-150',
          activeTab && groupCount > 1 && 'cursor-grab active:cursor-grabbing',
          !isFocused &&
            'group-data-[unfocused-split-group]/pane:opacity-65 group-data-[unfocused-split-group]/pane:hover:opacity-100',
        )}
      >
        {activeTab ? (
          <>
            <PaneIcon tab={activeTab} sessionState={activeSt} />
            {activeNode && (
              <span className="text-muted-foreground/70 hidden shrink-0 items-center gap-1.5 font-normal sm:inline-flex">
                <span className="max-w-[110px] truncate">{activeNode}</span>
                <span className="opacity-45">/</span>
              </span>
            )}
            <span className="text-foreground/92 min-w-0 truncate font-medium">{activeTitle}</span>
          </>
        ) : (
          <span className="text-muted-foreground/75 text-[12.5px]">空工作面板</span>
        )}
      </div>

      {/* Right: Pure workspace layout actions (Split / Zoom / Close pane) */}
      <div className="flex shrink-0 items-center gap-0.5 transition-opacity duration-150 group-data-[unfocused-split-group]/pane:opacity-55 group-data-[unfocused-split-group]/pane:hover:opacity-100 group-data-[unfocused-split-group]/pane:focus-within:opacity-100">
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

        {groupCount > 1 && (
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
            <Hint label="关闭分屏">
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
