import { type CSSProperties, useMemo, useRef, useState } from 'react'
import {
  ArrowLeft,
  Bell,
  BellOff,
  FileCode,
  Folder,
  Globe,
  LayoutGrid,
  Loader2,
  Maximize2,
  Menu,
  MessageSquare,
  Minimize2,
  MoreVertical,
  Pencil,
  PictureInPicture2,
  Pin,
  Plus,
  RotateCw,
  Server,
  Share2,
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
import { NewTabPopover } from '@/components/pane/NewTabPopover'
import { SettingsMenu } from '@/components/SettingsMenu'
import { ProgramIcon, ProgressPie } from '@/components/shell/ProgramIcon'
import { isSignalState, StatusDot } from '@/components/StatusDot'
import { ShareMenu } from '@/components/wm/ShareMenu'
import { useQuickTerminal } from '@/hooks/useQuickTerminal'
import { activityStore, useActivityStore } from '@/lib/activity'
import { formatChordForDisplay, keybindingsStore } from '@/lib/keybindings'
import {
  buildNodes,
  effectiveSessionCwd,
  effectiveSessionProgram,
  effectiveSessionProvider,
  emptyLabels,
  nodeName,
  sessionDisplayTitle,
  sessionSupportsChatToggle,
} from '@/lib/kore'
import {
  KORE_SESSION_MIME,
  KORE_TAB_MIME,
  type SessionDragPayload,
  type TabDragPayload,
} from '@/lib/pane/dnd'
import { paneStore, tabTitle, usePaneState } from '@/lib/pane/store'
import type { PaneTab, TabGroup } from '@/lib/pane/types'
import { projectBaseName } from '@/lib/projects'
import { useRosterCtx } from '@/lib/roster-context'
import { resolveProviderCapabilities } from '@/lib/runtime/client-runtime'
import { effectiveState, useSeenVersion } from '@/lib/seen'
import { activityToSignal, openProjectFiles as openProjectFilesAction, promoteSession } from '@/lib/session-actions'
import { useAutoTitleMode } from '@/lib/term/settings'
import { relativeLuminance } from '@/lib/term/themes'
import { setUi } from '@/lib/ui'
import { cn } from '@/lib/utils'

export interface TabGroupHeaderStripProps {
  group: TabGroup
  tabs: Record<string, PaneTab>
  isFocused: boolean
  groupCount: number
  zoomed: boolean
  mobile?: boolean
  paneWidth?: number
  onOpenMobileMenu?: () => void
  mobileHasAlert?: 'waiting' | 'done' | null
  reserveLeftSpacer?: boolean
  compact?: boolean
  canSplitRow?: boolean
  canSplitCol?: boolean
  programBg?: string | null
  onReloadTerminal?: (tabId: string) => void
  onTabDragStart?: (payload: TabDragPayload) => void
  onTabDragEnd?: () => void
}

function SplitRightSvg({ className }: { className?: string }) {
  return (
    <svg viewBox="0 0 16 16" fill="none" className={className} aria-hidden="true">
      <rect
        x="1.75"
        y="2.5"
        width="12.5"
        height="11"
        rx="2.25"
        stroke="currentColor"
        strokeWidth="1.25"
      />
      <path
        d="M9.25 3.1v9.8h2.85c.75 0 1.3-.55 1.3-1.3V4.4c0-.75-.55-1.3-1.3-1.3H9.25Z"
        fill="currentColor"
        fillOpacity="0.22"
      />
      <path d="M9.25 2.75v10.5" stroke="currentColor" strokeWidth="1.25" />
    </svg>
  )
}

function SplitDownSvg({ className }: { className?: string }) {
  return (
    <svg viewBox="0 0 16 16" fill="none" className={className} aria-hidden="true">
      <rect
        x="1.75"
        y="2.5"
        width="12.5"
        height="11"
        rx="2.25"
        stroke="currentColor"
        strokeWidth="1.25"
      />
      <path
        d="M2.35 9.25h11.3v2.35c0 .75-.55 1.3-1.3 1.3H3.65c-.75 0-1.3-.55-1.3-1.3V9.25Z"
        fill="currentColor"
        fillOpacity="0.22"
      />
      <path d="M2 9.25h12" stroke="currentColor" strokeWidth="1.25" />
    </svg>
  )
}

function providerDisplay(provider?: string): string {
  return resolveProviderCapabilities(provider || 'shell').label
}

function runtimeDisplay(runtime?: string): string {
  if (runtime === 'native-pty') return 'Native PTY'
  if (runtime === 'structured') return '原生'
  return 'tmux'
}

function PaneLeadIcon({
  tab,
  sessionState,
  isEphemeral,
}: {
  tab: PaneTab
  sessionState?: string
  isEphemeral?: boolean
}) {
  if (tab.kind === 'chat' || tab.kind === 'terminal') {
    if (isEphemeral) {
      return <Terminal className="size-3.5 shrink-0 text-emerald-500 dark:text-emerald-400" />
    }
    if (isSignalState(sessionState)) {
      return <StatusDot state={sessionState!} className="size-2 shrink-0" />
    }
    return tab.kind === 'chat' ? (
      <MessageSquare className="size-3.5 shrink-0 text-muted-foreground/70" />
    ) : (
      <Terminal className="size-3.5 shrink-0 text-muted-foreground/70" />
    )
  }
  switch (tab.kind) {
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
  paneWidth,
  onOpenMobileMenu,
  mobileHasAlert = null,
  reserveLeftSpacer = false,
  compact = false,
  canSplitRow = true,
  canSplitCol = true,
  programBg = null,
  onReloadTerminal,
  onTabDragStart,
  onTabDragEnd,
}: TabGroupHeaderStripProps) {
  useSeenVersion()
  useAutoTitleMode()
  const pane = usePaneState()
  const act = useActivityStore()
  const { roster, fetchedAt, refresh } = useRosterCtx()
  const quickTerm = useQuickTerminal()
  const [promoting, setPromoting] = useState(false)
  const [mobileNewOpen, setMobileNewOpen] = useState(false)
  const pendingMobileNewRef = useRef(false)
  const shareHostRef = useRef<HTMLSpanElement>(null)

  const prefix = roster?.prefix || 'kore-'
  const labels = roster?.labels || emptyLabels
  const nodes = useMemo(() => buildNodes(roster?.nodes || []), [roster])
  const visible = paneStore.visibleSessionKeys()

  const activeTab = group.activeTabId ? tabs[group.activeTabId] ?? null : null
  const isSessionTab =
    activeTab !== null && (activeTab.kind === 'chat' || activeTab.kind === 'terminal')
  const activeSession = isSessionTab
    ? roster?.sessions?.find((s) => s.node_ip === activeTab.node_ip && s.name === activeTab.name)
    : undefined
  const activeRuntime = activeSession?.runtime || (isSessionTab ? activeTab.runtime : undefined)
  const activeProvider = activeSession
    ? effectiveSessionProvider(activeSession)
    : isSessionTab
      ? activeTab.provider
      : undefined
  const isStructured = activeRuntime === 'structured'
  const isEphemeral =
    activeTab?.kind === 'terminal' && Boolean(activeTab.ephemeral ?? activeSession?.ephemeral)
  const canToggleSessionMode =
    isSessionTab &&
    !isStructured &&
    sessionSupportsChatToggle(activeSession, activeProvider)

  const activeStBase = activeSession ? effectiveState(activeSession, visible, fetchedAt) : undefined
  const activeSessionKey = isSessionTab ? `${activeTab.node_ip}/${activeTab.name}` : ''
  const activeTitle = activeSession
    ? sessionDisplayTitle(activeSession, labels.sessions[activeSessionKey]?.name)
    : activeTab
      ? tabTitle(activeTab, labels, prefix)
      : '空工作面板'
  const activeTitleTooltip =
    activeSession && activeSession.name
      ? `${activeTitle} · ${effectiveSessionCwd(activeSession)} (${activeSession.name})`
      : activeTitle
  const activeRecord = activeSessionKey ? act.bySession[activeSessionKey]?.[0] ?? null : null
  const activeSt = activityToSignal(activeRecord?.state) || activeStBase
  const isMuted = activeSessionKey ? act.mutedSessions.includes(activeSessionKey) : false
  const isUnread = activeSessionKey ? act.unreadSessions.includes(activeSessionKey) : false
  const activeProgram = activeSession
    ? effectiveSessionProgram(activeSession, activeRecord?.app)
    : activeRecord?.app || activeProvider || ''
  const showActiveProgress =
    typeof activeRecord?.progress === 'number' &&
    (activeRecord.state === 'working' || activeRecord.state === 'blocked') &&
    activityStore.shouldShowTabBadge(activeRecord.state)
  const showActiveStatusDot =
    isSignalState(activeSt) && activityStore.shouldShowTabBadge(activeSt)
  const bounceActiveBadge =
    act.matrix.animateBlockedTabs &&
    (activeRecord?.state === 'blocked' || activeRecord?.state === 'error' || activeSt === 'waiting')
  const floatShortcut = formatChordForDisplay(keybindingsStore.getBindingForCommand('pane.float'))
  const floatTooltip = floatShortcut ? `切换为悬浮窗 (${floatShortcut})` : '切换为悬浮窗'

  const requestCloseGroup = () => {
    window.dispatchEvent(
      new CustomEvent('kore:request-close-group', { detail: { groupId: group.id } }),
    )
  }

  const activeNodeIp = isSessionTab
    ? activeTab.node_ip
    : activeTab?.kind === 'files'
      ? activeTab.node_ip
      : ''
  const activeNode = activeNodeIp
    ? nodeName(activeNodeIp, nodes, labels) ||
      (isSessionTab ? activeTab.node : activeTab?.kind === 'files' ? activeTab.nodeName : '') ||
      activeNodeIp
    : ''
  const activeNodeColor = activeNodeIp ? nodes[activeNodeIp]?.color : undefined
  const activeCwd = isSessionTab
    ? (activeSession ? effectiveSessionCwd(activeSession) : activeTab.cwd || '')
    : activeTab?.kind === 'files'
      ? activeTab.path
      : ''
  const activeProjName = activeCwd ? projectBaseName(activeCwd) : ''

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

  const openProjectFiles = () => {
    if (!activeNodeIp) return
    void openProjectFilesAction({
      nodeIp: activeNodeIp,
      cwd: activeCwd,
      nodeName: activeNode,
      groupId: group.id,
      split: 'right',
    })
  }

  const openRenameActive = () => {
    if (!isSessionTab || !activeTab) return
    const key = `${activeTab.node_ip}/${activeTab.name}`
    setUi({
      rename: {
        kind: 'session',
        key,
        current: labels.sessions[key]?.name || '',
        placeholder: activeTab.name,
      },
    })
  }

  const handlePromote = async () => {
    if (!activeTab || activeTab.kind !== 'terminal' || promoting) return
    setPromoting(true)
    try {
      await promoteSession({
        tabId: activeTab.id,
        nodeIp: activeTab.node_ip,
        name: activeTab.name,
        label: activeTab.label || activeTab.name,
        onDone: refresh,
      })
    } finally {
      setPromoting(false)
    }
  }

  if (mobile) {
    const mobileHeaderBgCls =
      activeTab?.kind === 'chat'
        ? 'bg-chat-canvas text-foreground border-border/50'
        : 'bg-background/95 text-foreground border-border/60'

    return (
      <header
        data-pane-header=""
        data-mobile-header=""
        className={cn(
          'safe-top flex min-h-[52px] shrink-0 items-center gap-1.5 border-b px-2 select-none',
          mobileHeaderBgCls,
        )}
      >
        <button
          type="button"
          onClick={() => paneStore.setMainMode('overview')}
          aria-label="返回首页"
          className="text-muted-foreground hover:bg-accent hover:text-foreground relative flex size-10 shrink-0 items-center justify-center rounded-xl transition-colors"
        >
          <ArrowLeft className="size-[19px]" />
          {mobileHasAlert && (
            <span
              className={cn(
                'absolute top-2.5 right-2 size-1.5 rounded-full',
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
          {isSessionTab && activeProgram && <ProgramIcon program={activeProgram} size="xs" />}
          {showActiveStatusDot && <StatusDot state={activeSt!} className="size-2 shrink-0" />}
          <span className="text-foreground min-w-0 truncate text-[15.5px] font-medium" title={activeTitleTooltip}>
            {activeTitle}
          </span>
        </div>

        <div className="flex shrink-0 items-center gap-0.5">
          {/* Anchored unified NewTabPopover for mobile `⋯ -> 新建终端 / 会话` */}
          <NewTabPopover
            groupId={group.id}
            activeTab={activeTab}
            open={mobileNewOpen}
            onOpenChange={setMobileNewOpen}
            align="end"
            anchor={
              <div className="inline-flex">
                <DropdownMenu>
                  <DropdownMenuTrigger asChild>
                    <button
                      type="button"
                      aria-label="更多会话操作"
                      className="text-muted-foreground hover:bg-accent hover:text-foreground flex size-10 items-center justify-center rounded-xl transition-colors"
                    >
                      <MoreVertical className="size-[18px]" strokeWidth={1.85} />
                    </button>
                  </DropdownMenuTrigger>
                  <DropdownMenuContent
                    align="end"
                    className="w-48"
                    onCloseAutoFocus={(e) => {
                      if (pendingMobileNewRef.current) {
                        e.preventDefault()
                        pendingMobileNewRef.current = false
                        setMobileNewOpen(true)
                      }
                    }}
                  >
                    <DropdownMenuItem onSelect={() => onOpenMobileMenu?.()}>
                      <Menu className="size-4" /> 打开工作区侧栏
                    </DropdownMenuItem>
                    <DropdownMenuItem
                      onSelect={() => {
                        pendingMobileNewRef.current = true
                      }}
                    >
                      <Plus className="size-4" /> 新建终端 / 会话
                    </DropdownMenuItem>
                    {isSessionTab && (
                      <DropdownMenuItem onSelect={openRenameActive}>
                        <Pencil className="size-4" /> 重命名会话
                      </DropdownMenuItem>
                    )}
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
                        <DropdownMenuItem onSelect={requestCloseGroup}>
                          <X className="size-4" /> 关闭当前面板
                        </DropdownMenuItem>
                      </>
                    )}
                  </DropdownMenuContent>
                </DropdownMenu>
              </div>
            }
          />

          {canToggleSessionMode && activeTab && isSessionTab && (
            <div data-session-mode-switch="" className="inline-flex items-center">
              {activeTab.kind === 'chat' ? (
                <button
                  type="button"
                  aria-label="终端"
                  title="切换到终端"
                  onClick={() => paneStore.setTabMode(activeTab.id, 'terminal')}
                  className="text-muted-foreground hover:bg-accent hover:text-foreground flex size-10 items-center justify-center rounded-xl transition-colors"
                >
                  <Terminal className="size-[18px]" strokeWidth={1.85} />
                </button>
              ) : (
                <button
                  type="button"
                  aria-label="对话"
                  title="切换到对话"
                  onClick={() => paneStore.setTabMode(activeTab.id, 'chat')}
                  className="text-muted-foreground hover:bg-accent hover:text-foreground flex size-10 items-center justify-center rounded-xl transition-colors"
                >
                  <MessageSquare className="size-[18px]" strokeWidth={1.85} />
                </button>
              )}
            </div>
          )}

          <SettingsMenu placement="topbar" />
        </div>
      </header>
    )
  }

  const hasLeftControls =
    isEphemeral || canToggleSessionMode || activeTab?.kind === 'terminal'

  // Desktop: Unified single-row T3/Antigravity pane header (40px top row, compact 30px on lower vertical splits)
  // Soft Onyx invariant: NO unfocused opacity dimming on pane content or chrome clarity.
  const headerHidden = pane.paneHeaderVisibility === 'hidden'
  const headerHoverOnly = pane.paneHeaderVisibility === 'hover'

  if (headerHidden) return null

  const effectiveW = (paneWidth || 1000) - (reserveLeftSpacer ? 84 : 0)
  const collapseSecondary = effectiveW < 680
  const iconOnlyModeSwitch = effectiveW < 470
  const showMachineCrumb = effectiveW >= 540
  const showProjectCrumb = effectiveW >= 410
  const showRuntimeTag = effectiveW >= 760

  // WCAG luminance contrast selection when `fillIncludeHeader` paints programBg onto the header
  const programBgTone: 'dark' | 'light' | null = programBg
    ? relativeLuminance(programBg) < 0.45
      ? 'dark'
      : 'light'
    : null
  const programBgStyle: CSSProperties | undefined = programBg
    ? programBgTone === 'dark'
      ? ({
          backgroundColor: programBg,
          color: '#f5f5f7',
          '--foreground': '#f5f5f7',
          '--muted-foreground': 'rgba(245, 245, 247, 0.72)',
          '--border': 'rgba(255, 255, 255, 0.14)',
        } as CSSProperties)
      : ({
          backgroundColor: programBg,
          color: '#111113',
          '--foreground': '#111113',
          '--muted-foreground': 'rgba(17, 17, 19, 0.65)',
          '--border': 'rgba(17, 17, 19, 0.12)',
        } as CSSProperties)
    : undefined

  return (
    <div
      data-pane-header=""
      data-focused={isFocused ? 'true' : undefined}
      data-program-tone={programBgTone || undefined}
      style={programBgStyle}
      className={cn(
        '@container flex shrink-0 items-center justify-between gap-2 bg-transparent pr-1 transition-[padding-left,opacity] duration-150 select-none',
        compact ? 'h-[30px]' : 'h-[var(--chrome-header-h)]',
        reserveLeftSpacer ? 'pl-[84px]' : 'pl-1.5',
        programBg && (pane.density === 'compact' ? 'rounded-t-[4px] rounded-b-none' : 'rounded-t-[10px] rounded-b-none'),
        programBgTone === 'dark' && 'dark',
        headerHoverOnly &&
          'bg-popover/92 border-border/50 pointer-events-none absolute inset-x-0 top-0 z-20 border-b opacity-0 shadow-xs backdrop-blur-md group-hover/pane:pointer-events-auto group-hover/pane:opacity-100 focus-within:pointer-events-auto focus-within:opacity-100',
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
      {/* Left: Single-row breadcrumb (ProgramIcon · Status · Machine / Project / Session) */}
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
        className={cn(
          'flex min-w-[120px] flex-1 items-center gap-1.5 overflow-hidden rounded-lg px-1 py-0.5 text-[12.5px]',
          activeTab && groupCount > 1 && 'cursor-grab active:cursor-grabbing',
        )}
      >
        {activeTab ? (
          <>
            {isSessionTab && activeProgram ? (
              <ProgramIcon program={activeProgram} size="xs" />
            ) : (
              <PaneLeadIcon tab={activeTab} isEphemeral={isEphemeral} />
            )}
            {showActiveProgress ? (
              <ProgressPie
                progress={activeRecord!.progress!}
                color={activeRecord!.state === 'blocked' ? 'var(--st-waiting)' : 'var(--st-busy)'}
              />
            ) : showActiveStatusDot ? (
              <StatusDot
                state={activeSt!}
                className={cn('size-2 shrink-0', bounceActiveBadge && 'kore-activity-bounce')}
              />
            ) : null}
            {isUnread && (
              <span
                className="size-1.5 shrink-0 rounded-full bg-[var(--st-done)]"
                title="未读"
                aria-label="未读"
              />
            )}

            {/* Machine label (hidden on narrow splits so repo & session title always remain legible) */}
            {activeNode && showMachineCrumb && (
              <>
                <span
                  className="text-muted-foreground/75 hidden shrink-0 items-center gap-1 sm:inline-flex"
                  title={`${activeNode}${activeNodeIp ? ` (${activeNodeIp})` : ''}`}
                >
                  <Server className="size-3 shrink-0 opacity-65" />
                  {Object.keys(nodes).length > 1 && activeNodeColor && (
                    <span
                      className="size-1.5 shrink-0 rounded-full opacity-80"
                      style={{ background: activeNodeColor }}
                      aria-hidden
                    />
                  )}
                  <span className="max-w-[76px] truncate">{activeNode}</span>
                </span>
                <span className="text-muted-foreground/30 hidden shrink-0 sm:inline" aria-hidden>
                  /
                </span>
              </>
            )}

            {/* Project folder breadcrumb (click to open files on right) */}
            {activeProjName && isSessionTab && showProjectCrumb && (
              <>
                <Hint label="浏览项目文件" side="bottom">
                  <button
                    type="button"
                    onClick={(e) => {
                      e.stopPropagation()
                      openProjectFiles()
                    }}
                    disabled={!activeCwd.startsWith('/')}
                    className="text-muted-foreground/80 hover:bg-foreground/[0.06] hover:text-foreground inline-flex min-w-0 max-w-[130px] shrink items-center gap-1 rounded-md px-1 py-0.5 font-mono text-[12px] transition-colors disabled:hover:bg-transparent"
                  >
                    <Folder className="size-3 shrink-0 opacity-65" />
                    <span className="truncate">{activeProjName}</span>
                  </button>
                </Hint>
                <span className="text-muted-foreground/30 shrink-0" aria-hidden>
                  /
                </span>
              </>
            )}

            {/* Session / pane title (double-click to rename session) */}
            <span
              onDoubleClick={
                isSessionTab
                  ? (e) => {
                      e.stopPropagation()
                      openRenameActive()
                    }
                  : undefined
              }
              className="text-foreground/95 min-w-[48px] flex-1 truncate font-medium"
              title={isSessionTab ? `${activeTitleTooltip} · 双击重命名` : activeTitleTooltip}
            >
              {activeTitle}
            </span>

            {/* Quiet inline runtime / ephemeral tag (wide panes only) */}
            {isEphemeral ? (
              <span className="ml-1 inline-flex shrink-0 items-center gap-1 rounded-full bg-emerald-500/12 px-2 py-0.5 text-[10.5px] font-medium text-emerald-600 dark:text-emerald-300/90">
                <span>临时终端</span>
                {showRuntimeTag && <span className="opacity-60">· Native PTY</span>}
              </span>
            ) : isSessionTab && showRuntimeTag ? (
              <span className="text-muted-foreground/50 ml-1 inline-flex shrink-0 items-center gap-1 font-mono text-[11px]">
                <span>{providerDisplay(activeProvider)}</span>
                <span className="opacity-50">·</span>
                <span>{runtimeDisplay(activeRuntime)}</span>
              </span>
            ) : null}
          </>
        ) : (
          <span className="text-muted-foreground/70 truncate text-[12.5px]">空工作面板</span>
        )}
      </div>

      {/* Right: Sleek view toggle + terminal controls + T3-style visual SVG split buttons */}
      <div className="relative flex shrink-0 items-center gap-1">
        {isEphemeral && !collapseSecondary && (
          <Hint label="固定为持久终端" side="bottom">
            <button
              type="button"
              disabled={promoting}
              onClick={() => void handlePromote()}
              aria-label="固定到侧栏"
              className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground inline-flex h-[24px] shrink-0 items-center gap-1 rounded-full border border-border/60 bg-foreground/[0.03] px-2 text-[11px] font-medium transition-colors disabled:opacity-50"
            >
              {promoting ? (
                <Loader2 className="size-3 animate-spin" />
              ) : (
                <Pin className="size-3" />
              )}
              <span>固定</span>
            </button>
          </Hint>
        )}

        {/* Redesigned sleek pill toggle for Chat <-> Terminal */}
        {canToggleSessionMode && activeTab && isSessionTab && (
          <div
            role="group"
            aria-label="切换对话或终端视图"
            data-session-mode-switch=""
            className="inline-flex h-[26px] shrink-0 items-center rounded-full bg-foreground/[0.055] p-[2px] ring-1 ring-foreground/[0.06]"
          >
            <button
              type="button"
              aria-pressed={activeTab.kind === 'chat'}
              aria-label="对话视图"
              title="对话"
              onClick={() => paneStore.setTabMode(activeTab.id, 'chat')}
              className={cn(
                'inline-flex h-[22px] items-center gap-1 rounded-full text-[11.5px] font-medium transition-all duration-150',
                iconOnlyModeSwitch ? 'px-2' : 'px-2.5',
                activeTab.kind === 'chat'
                  ? 'bg-background text-foreground shadow-[0_1px_2px_rgba(0,0,0,0.14)] dark:bg-white/[0.12] dark:text-zinc-50 dark:shadow-[0_1px_3px_rgba(0,0,0,0.35)]'
                  : 'text-muted-foreground/75 hover:text-foreground',
              )}
            >
              <MessageSquare className="size-3 opacity-80" />
              {!iconOnlyModeSwitch && <span>对话</span>}
            </button>
            <button
              type="button"
              aria-pressed={activeTab.kind === 'terminal'}
              aria-label="终端视图"
              title="终端"
              onClick={() => paneStore.setTabMode(activeTab.id, 'terminal')}
              className={cn(
                'inline-flex h-[22px] items-center gap-1 rounded-full text-[11.5px] font-medium transition-all duration-150',
                iconOnlyModeSwitch ? 'px-2' : 'px-2.5',
                activeTab.kind === 'terminal'
                  ? 'bg-background text-foreground shadow-[0_1px_2px_rgba(0,0,0,0.14)] dark:bg-white/[0.12] dark:text-zinc-50 dark:shadow-[0_1px_3px_rgba(0,0,0,0.35)]'
                  : 'text-muted-foreground/75 hover:text-foreground',
              )}
            >
              <Terminal className="size-3 opacity-80" />
              {!iconOnlyModeSwitch && <span>终端</span>}
            </button>
          </div>
        )}

        {!collapseSecondary && (activeTab?.kind === 'terminal' || activeTab?.kind === 'chat') && (
          <div className="flex items-center gap-0.5">
            {activeSessionKey && (
              <Hint label={isMuted ? '取消静音此标签' : '静音此标签通知'} side="bottom">
                <button
                  type="button"
                  onClick={() => activityStore.toggleMute(activeSessionKey)}
                  aria-label={isMuted ? '取消静音' : '静音此标签'}
                  className={cn(
                    'flex size-7 items-center justify-center rounded-full transition-colors',
                    isMuted
                      ? 'bg-[var(--warn-bg)] text-[var(--warn)]'
                      : 'text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground',
                  )}
                >
                  {isMuted ? <BellOff className="size-3.5" /> : <Bell className="size-3.5" />}
                </button>
              </Hint>
            )}
            {!isEphemeral && (
              <ShareMenu
                nodeIp={activeTab.node_ip}
                name={activeTab.name}
                currentView={activeTab.kind === 'chat' ? 'chat' : 'terminal'}
              />
            )}
            {activeTab.kind === 'terminal' && (
              <Hint label="重连终端" side="bottom">
                <button
                  type="button"
                  onClick={() => onReloadTerminal?.(activeTab.id)}
                  aria-label="重连终端"
                  className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground flex size-7 items-center justify-center rounded-full transition-colors"
                >
                  <RotateCw className="size-3.5" />
                </button>
              </Hint>
            )}
          </div>
        )}

        {!collapseSecondary && hasLeftControls && (
          <span className="mx-0.5 h-3.5 w-px shrink-0 bg-border/60" aria-hidden />
        )}

        {/* Hidden anchor for ShareMenu when secondary actions collapse into the overflow menu */}
        {collapseSecondary && isSessionTab && !isEphemeral && activeTab && (
          <span
            ref={shareHostRef}
            className="pointer-events-none absolute top-1/2 right-8 size-0 overflow-hidden opacity-0"
            aria-hidden="true"
          >
            <ShareMenu
              nodeIp={activeTab.node_ip}
              name={activeTab.name}
              currentView={activeTab.kind === 'chat' ? 'chat' : 'terminal'}
            />
          </span>
        )}

        {/* T3-style direct visual SVG split buttons + REX zero-friction new terminal popover + compact overflow menu */}
        <div className="flex items-center gap-0.5" data-pane-layout-controls="">
          <NewTabPopover
            groupId={group.id}
            activeTab={activeTab}
            align="end"
            hint="新建终端 / 标签"
            hintSide="bottom"
          />
          {!collapseSecondary && (
            <Hint label="向下分屏" side="bottom">
              <button
                type="button"
                disabled={!canSplitCol || quickTerm.busy}
                aria-label="向下分屏"
                onClick={(e) => {
                  if (e.shiftKey) openNewSplitTerminal('down')
                  else paneStore.splitGroup(group.id, 'col')
                }}
                className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground flex size-7 items-center justify-center rounded-full transition-colors disabled:pointer-events-none disabled:opacity-35"
              >
                <SplitDownSvg className="size-[16px]" />
              </button>
            </Hint>
          )}

          <Hint label="向右分屏" side="bottom">
            <button
              type="button"
              disabled={!canSplitRow || quickTerm.busy}
              aria-label="向右分屏"
              onClick={(e) => {
                if (e.shiftKey) openNewSplitTerminal('right')
                else paneStore.splitGroup(group.id, 'row')
              }}
              className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground flex size-7 items-center justify-center rounded-full transition-colors disabled:pointer-events-none disabled:opacity-35"
            >
              <SplitRightSvg className="size-[16px]" />
            </button>
          </Hint>

          {!collapseSecondary && activeTab && (
            <Hint label={floatTooltip} side="bottom">
              <button
                type="button"
                onClick={() => paneStore.floatGroup(group.id)}
                aria-label="悬浮当前面板"
                className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground flex size-7 items-center justify-center rounded-full transition-colors"
              >
                <PictureInPicture2 className="size-3.5" />
              </button>
            </Hint>
          )}

          {collapseSecondary && (
            <DropdownMenu>
              <DropdownMenuTrigger asChild>
                <button
                  type="button"
                  aria-label="更多面板操作"
                  title="更多操作"
                  className={cn(
                    'flex size-7 items-center justify-center rounded-full transition-colors',
                    isMuted
                      ? 'bg-[var(--warn-bg)] text-[var(--warn)]'
                      : 'text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground',
                  )}
                >
                  <MoreVertical className="size-3.5" />
                </button>
              </DropdownMenuTrigger>
              <DropdownMenuContent align="end" sideOffset={4} className="w-48">
                <DropdownMenuItem
                  disabled={!canSplitCol || quickTerm.busy}
                  onSelect={() => paneStore.splitGroup(group.id, 'col')}
                >
                  <SplitDownSvg className="size-3.5" /> 向下分屏
                </DropdownMenuItem>
                {activeTab && (
                  <DropdownMenuItem onSelect={() => paneStore.floatGroup(group.id)}>
                    <PictureInPicture2 className="size-3.5" />
                    <span className="flex-1">悬浮当前面板</span>
                    {floatShortcut && (
                      <span className="text-muted-foreground font-mono text-[10px]">
                        {floatShortcut}
                      </span>
                    )}
                  </DropdownMenuItem>
                )}
                {isEphemeral && (
                  <DropdownMenuItem disabled={promoting} onSelect={() => void handlePromote()}>
                    <Pin className="size-3.5" /> 固定为持久终端
                  </DropdownMenuItem>
                )}
                {activeSessionKey && (
                  <>
                    <DropdownMenuSeparator />
                    <DropdownMenuItem onSelect={() => activityStore.toggleMute(activeSessionKey)}>
                      {isMuted ? <Bell className="size-3.5" /> : <BellOff className="size-3.5" />}
                      {isMuted ? '取消静音此标签' : '静音此标签通知'}
                    </DropdownMenuItem>
                  </>
                )}
                {isSessionTab && (
                  <DropdownMenuItem onSelect={openRenameActive}>
                    <Pencil className="size-3.5" /> 重命名会话
                  </DropdownMenuItem>
                )}
                {isSessionTab && !isEphemeral && (
                  <DropdownMenuItem
                    onSelect={() => {
                      requestAnimationFrame(() => {
                        shareHostRef.current?.querySelector('button')?.click()
                      })
                    }}
                  >
                    <Share2 className="size-3.5" /> 分享会话
                  </DropdownMenuItem>
                )}
                {activeTab?.kind === 'terminal' && (
                  <DropdownMenuItem onSelect={() => onReloadTerminal?.(activeTab.id)}>
                    <RotateCw className="size-3.5" /> 重连终端
                  </DropdownMenuItem>
                )}
              </DropdownMenuContent>
            </DropdownMenu>
          )}

          {groupCount > 1 && (
            <>
              <Hint label={zoomed ? '还原分屏' : '最大化面板'} side="bottom">
                <button
                  type="button"
                  onClick={() => paneStore.toggleZoom(group.id)}
                  aria-label={zoomed ? '还原分屏' : '最大化面板'}
                  className={cn(
                    'flex size-7 items-center justify-center rounded-full transition-colors',
                    zoomed
                      ? 'bg-foreground/[0.1] text-foreground'
                      : 'text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground',
                  )}
                >
                  {zoomed ? (
                    <Minimize2 className="size-3.5" />
                  ) : (
                    <Maximize2 className="size-3.5" />
                  )}
                </button>
              </Hint>
              <Hint label="关闭分屏" side="bottom">
                <button
                  type="button"
                  onClick={requestCloseGroup}
                  aria-label="关闭面板"
                  className="text-muted-foreground hover:bg-[var(--bad-bg)] hover:text-[var(--bad)] flex size-7 items-center justify-center rounded-full transition-colors"
                >
                  <X className="size-3.5" />
                </button>
              </Hint>
            </>
          )}
        </div>
      </div>
    </div>
  )
}
