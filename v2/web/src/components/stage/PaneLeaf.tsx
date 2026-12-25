import { useEffect, useRef, useState } from 'react'
import {
  ArrowLeft,
  Bell,
  Eraser,
  FileCode,
  Folder,
  FolderOpen,
  Globe,
  History,
  LayoutGrid,
  LayoutPanelLeft,
  Maximize2,
  Menu,
  Minimize2,
  MoreHorizontal,
  Pencil,
  PictureInPicture2,
  Plus,
  PlusSquare,
  RotateCcw,
  RotateCw,
  Scale,
  Server,
  Settings,
  Share2,
  Terminal,
  Unplug,
  WifiOff,
  X,
} from 'lucide-react'
import { toast } from 'sonner'
import type { BlockRuntimeMeta } from '@/core/objectModel'
import { resolvePanelKind, type PanelConfig } from '@/core/protocol'
import { appStore } from '@/core/store'
import { useI18n } from '@/core/useI18n'
import type { ActivityRecord, PaneTab, SessionBlock } from '@/core/types'
import { cn } from '@/core/utils'
import { TerminalPane } from '@/terminal/TerminalPane'
import { ProgramIcon } from '@/components/icons/ProgramIcon'
import { ProgressPie } from '@/components/icons/ProgressPie'
import { StatusDot, isSignalState } from '@/components/icons/StatusDot'
import {
  basenameOf,
  effectiveSessionState,
  humanSessionTitle,
  nodeDotColor,
  providerDisplayLabel,
  sessionProvider,
  shortCwd,
} from '@/components/shell/helpers'

const DRAG_BLOCK_MIME = 'application/x-kore-block'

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

export function PaneLeaf({
  tab,
  v21SessionId,
  v21BlockId,
  v21LayerKind,
  v21Flavor,
  blockMeta,
  remoteHostLabel,
  blockReachable = true,
  focused,
  visible,
  zoomed,
  otherZoomed,
  paneCount,
  reserveLeftSpacer = false,
  compactHeader = false,
  mobile,
  mobileHasAlert = null,
  multiHost,
  session,
  activity,
  reloadKey,
  onReload,
  onPanelConfigChange,
  onOpenMobileMenu,
  onOpenSettings,
  onOpenShare,
  renderFiles,
  renderBrowser,
}: {
  tab: PaneTab
  v21SessionId?: string
  v21BlockId?: string
  v21LayerKind?: 'tiled' | 'floating'
  v21Flavor?: string
  blockMeta?: BlockRuntimeMeta
  remoteHostLabel?: string | null
  blockReachable?: boolean
  focused: boolean
  visible: boolean
  zoomed: boolean
  otherZoomed: boolean
  paneCount: number
  reserveLeftSpacer?: boolean
  compactHeader?: boolean
  mobile: boolean
  mobileHasAlert?: 'waiting' | 'done' | null
  multiHost: boolean
  session: SessionBlock | null
  activity?: ActivityRecord
  reloadKey: number
  onReload: () => void
  onPanelConfigChange?: (patch: PanelConfig) => void
  onOpenMobileMenu?: () => void
  onOpenSettings?: () => void
  onOpenShare: (s: SessionBlock) => void
  renderFiles: (
    tab: Extract<PaneTab, { kind: 'files' }>,
    onConfigChange?: (patch: PanelConfig) => void,
  ) => React.ReactNode
  renderBrowser: (
    tab: Extract<PaneTab, { kind: 'browser' }>,
    onConfigChange?: (patch: PanelConfig) => void,
    blockId?: string,
  ) => React.ReactNode
}) {
  const { t } = useI18n()
  const [renaming, setRenaming] = useState(false)
  const [renameDraft, setRenameDraft] = useState('')
  const [menuOpen, setMenuOpen] = useState(false)
  const [splitMenuOpen, setSplitMenuOpen] = useState(false)
  const [swapDropTarget, setSwapDropTarget] = useState(false)
  const [bellRinging, setBellRinging] = useState(false)
  const menuRef = useRef<HTMLDivElement>(null)
  const splitMenuRef = useRef<HTMLDivElement>(null)
  const renameRef = useRef<HTMLInputElement>(null)

  const lastBellAt = blockMeta?.lastBellAt
  useEffect(() => {
    if (!lastBellAt) return
    if (Date.now() - lastBellAt > 6_000) return
    setBellRinging(true)
    const t = window.setTimeout(() => setBellRinging(false), 4_500)
    return () => window.clearTimeout(t)
  }, [lastBellAt])

  useEffect(() => {
    if (!menuOpen && !splitMenuOpen) return
    const onDown = (e: MouseEvent) => {
      if (menuOpen && menuRef.current && !menuRef.current.contains(e.target as Node)) setMenuOpen(false)
      if (splitMenuOpen && splitMenuRef.current && !splitMenuRef.current.contains(e.target as Node)) {
        setSplitMenuOpen(false)
      }
    }
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        setMenuOpen(false)
        setSplitMenuOpen(false)
      }
    }
    window.addEventListener('mousedown', onDown)
    window.addEventListener('keydown', onKey)
    return () => {
      window.removeEventListener('mousedown', onDown)
      window.removeEventListener('keydown', onKey)
    }
  }, [menuOpen, splitMenuOpen])

  useEffect(() => {
    if (renaming) {
      window.setTimeout(() => {
        renameRef.current?.focus()
        renameRef.current?.select()
      }, 10)
    }
  }, [renaming])

  const panelKind = resolvePanelKind({ flavor: v21Flavor })
  const isCustomPanel = panelKind === 'custom'
  const isTerminal = tab.kind === 'terminal' && !isCustomPanel
  const nodeIp = 'node_ip' in tab ? tab.node_ip || '' : ''
  const nodeLabel = remoteHostLabel || (isTerminal || nodeIp ? appStore.nodeLabel(nodeIp) : '')
  const liveCwd = isTerminal
    ? blockMeta?.pwd || session?.live_cwd || session?.cwd || tab.cwd || '~'
    : tab.kind === 'files'
      ? tab.path
      : ''
  const projName = liveCwd ? basenameOf(liveCwd) : ''
  const prog = isTerminal
    ? blockMeta?.primaryStatus?.effective_app ||
      blockMeta?.primaryStatus?.app ||
      activity?.app ||
      sessionProvider(session) ||
      tab.provider ||
      'shell'
    : ''
  const v21ActivityState = blockMeta?.activityState
  const effState = isTerminal
    ? v21ActivityState === 'blocked'
      ? 'waiting'
      : v21ActivityState === 'error'
        ? 'error'
        : v21ActivityState === 'working'
          ? 'busy'
          : v21ActivityState === 'done'
            ? 'done'
            : effectiveSessionState(session, activity)
    : 'idle'
  const showDot = isTerminal && isSignalState(effState)
  const isEphemeral = isTerminal && Boolean(tab.ephemeral ?? session?.ephemeral)
  const progressState = blockMeta?.progress?.state ?? null
  const progressValue =
    blockMeta?.primaryStatus?.progress ??
    blockMeta?.progress?.progress ??
    null
  const progressIndeterminate = progressState === 'indeterminate'
  const hasProgress = isTerminal && (progressValue !== null || progressIndeterminate)
  const progressBarTone =
    progressState === 'error'
      ? 'bg-[var(--bad)]'
      : progressState === 'paused' || progressState === 'warning'
        ? 'bg-[var(--warn)]'
        : 'bg-[var(--info)]'

  const exitCode = blockMeta?.lastExit?.exit_code ?? blockMeta?.semanticPrompt?.exitCode
  const resumeRecords = blockMeta?.programResume?.records ?? []
  const oscStatusLabel =
    v21ActivityState === 'blocked'
      ? `${t('pane.oscWaiting')}${blockMeta?.primaryStatus?.kind && blockMeta.primaryStatus.kind !== 'none' ? ` · ${blockMeta.primaryStatus.kind}` : ''}`
      : v21ActivityState === 'error'
        ? t('pane.oscError')
        : v21ActivityState === 'done'
          ? t('pane.oscDone')
          : v21ActivityState === 'working'
            ? t('pane.oscWorking')
            : null

  const title = isCustomPanel
    ? (tab.kind === 'terminal' ? tab.label : undefined) || v21Flavor || t('flavor.custom')
    : isTerminal
      ? blockMeta?.title?.trim() ||
        (session
          ? humanSessionTitle(session, appStore.sessionTitle(session))
          : tab.label || shortCwd(tab.cwd) || t('flavor.terminal'))
      : tab.kind === 'files'
        ? tab.selectedFile
          ? basenameOf(tab.selectedFile)
          : basenameOf(tab.path) || t('flavor.file')
        : tab.kind === 'browser'
          ? tab.url || t('flavor.browser')
          : t('app.clusterOverview')

  const leadIcon = isTerminal ? (
    <ProgramIcon program={prog} size="xs" />
  ) : tab.kind === 'files' ? (
    <span className="inline-flex size-[17px] shrink-0 items-center justify-center rounded-[5px] bg-[var(--claude)]/15 text-[var(--claude)]">
      {tab.selectedFile ? <FileCode className="size-3" /> : <Folder className="size-3" />}
    </span>
  ) : tab.kind === 'browser' ? (
    <span className="inline-flex size-[17px] shrink-0 items-center justify-center rounded-[5px] bg-[var(--info-bg)] text-[var(--info)]">
      <Globe className="size-3" />
    </span>
  ) : (
    <LayoutGrid className="size-3.5 shrink-0 text-[var(--brand)]" />
  )

  const canRename = Boolean(v21SessionId && v21BlockId)
  const canDragSwap = Boolean(!mobile && v21SessionId && v21BlockId && v21LayerKind === 'tiled' && paneCount > 1)

  const beginRename = () => {
    if (!canRename) return
    setRenameDraft(tab.kind === 'terminal' ? tab.label || title : title)
    setRenaming(true)
    setMenuOpen(false)
  }

  const commitRename = async () => {
    const next = renameDraft.trim()
    setRenaming(false)
    if (!next || !v21SessionId || !v21BlockId) return
    try {
      await appStore.renameBlock(v21SessionId, v21BlockId, next)
    } catch {
      toast.error(t('pane.renamePanelFailed'))
    }
  }

  const handleSplitFlavor = (direction: 'right' | 'down', flavor: 'terminal' | 'file' | 'browser') => {
    setSplitMenuOpen(false)
    setMenuOpen(false)
    const dir = direction === 'down' ? 'vertical' : 'horizontal'
    if (flavor === 'file') {
      appStore.openFiles(nodeIp, liveCwd || '~', {
        split: direction,
        sessionId: v21SessionId,
        anchorBlockId: v21BlockId,
      })
      return
    }
    if (flavor === 'browser') {
      appStore.openBrowser('', {
        node_ip: nodeIp || undefined,
        split: direction,
        sessionId: v21SessionId,
        anchorBlockId: v21BlockId,
      })
      return
    }
    if (v21SessionId && v21BlockId) {
      void appStore.splitPane(dir, v21BlockId, { cwd: liveCwd || undefined })
    } else {
      void appStore.launchTerminal({
        node_ip: nodeIp || undefined,
        cwd: liveCwd || '~',
        split: direction,
      })
    }
  }

  const handleFloatFlavor = (flavor: 'terminal' | 'file' | 'browser') => {
    setSplitMenuOpen(false)
    setMenuOpen(false)
    if (flavor === 'file') {
      appStore.openFiles(nodeIp, liveCwd || '~', { floating: true, sessionId: v21SessionId })
      return
    }
    if (flavor === 'browser') {
      appStore.openBrowser('', { node_ip: nodeIp || undefined, floating: true, sessionId: v21SessionId })
      return
    }
    if (v21SessionId) {
      void appStore.createFloatingLayer({ sessionId: v21SessionId, cwd: liveCwd || undefined })
    }
  }

  const handleClear = () => {
    setMenuOpen(false)
    const bid = v21BlockId || (tab.kind === 'terminal' ? tab.entity_id || tab.name : '')
    if (!bid) return
    void appStore.clearTerminal(v21SessionId, bid, tab.id)
  }

  const handleReset = () => {
    setMenuOpen(false)
    const bid = v21BlockId || (tab.kind === 'terminal' ? tab.entity_id || tab.name : '')
    if (!bid) return
    void appStore.resetTerminal(v21SessionId, bid, tab.id)
    toast.success(t('pane.terminalResetToast'))
  }

  return (
    <section
      data-pane-card=""
      data-panel-kind={tab.kind}
      data-active-pane={focused ? '' : undefined}
      data-single-pane={paneCount <= 1 ? '' : undefined}
      data-pane-zoomed={zoomed ? '' : undefined}
      onPointerEnter={() => {
        if (v21BlockId) appStore.setHoveredBlockId(v21BlockId)
      }}
      onPointerLeave={() => {
        if (v21BlockId && appStore.getSnapshot().hoveredBlockId === v21BlockId) {
          appStore.setHoveredBlockId(null)
        }
      }}
      onPointerDownCapture={() => {
        if (focused) return
        if (v21SessionId && v21BlockId) void appStore.focusBlock(v21SessionId, v21BlockId)
        else appStore.focusPane(tab.id)
      }}
      onDragOver={(e) => {
        if (!canDragSwap || !e.dataTransfer.types.includes(DRAG_BLOCK_MIME)) return
        e.preventDefault()
        e.dataTransfer.dropEffect = 'move'
        if (!swapDropTarget) setSwapDropTarget(true)
      }}
      onDragLeave={() => {
        if (swapDropTarget) setSwapDropTarget(false)
      }}
      onDrop={(e) => {
        if (!canDragSwap || !v21SessionId || !v21BlockId) return
        const dragged = e.dataTransfer.getData(DRAG_BLOCK_MIME)
        setSwapDropTarget(false)
        if (!dragged || dragged === v21BlockId) return
        e.preventDefault()
        void appStore.swapBlocks(v21SessionId, dragged, v21BlockId)
      }}
      className={cn(
        'group/pane relative flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden',
        mobile ? 'bg-background rounded-none border-0' : 'bg-transparent',
        zoomed
          ? 'absolute inset-0 z-20'
          : otherZoomed
            ? 'pointer-events-none invisible z-0'
            : 'z-10',
      )}
    >
      {mobile ? (
        <header
          data-pane-header=""
          data-mobile-header=""
          className="safe-top border-border/60 bg-background/95 text-foreground flex min-h-[52px] shrink-0 items-center gap-1.5 border-b px-2 select-none"
        >
          <button
            type="button"
            onClick={() => appStore.setMainView('overview')}
            aria-label={t('pane.backHome')}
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
            {leadIcon}
            {showDot && <StatusDot state={effState} className="size-2 shrink-0" />}
            {remoteHostLabel && (
              <span className="bg-[var(--info-bg)] text-[var(--info)] inline-flex shrink-0 items-center gap-1 rounded-full px-1.5 py-0.2 font-mono text-[10px]">
                <Server className="size-2.5" />
                {remoteHostLabel}
              </span>
            )}
            <span className="text-foreground min-w-0 truncate text-[15.5px] font-medium" title={title}>
              {title}
            </span>
            {hasProgress && <ProgressPie progress={progressValue} state={progressState} />}
            {bellRinging && (
              <Bell className="kore-bell-pulse size-3.5 shrink-0 text-[var(--warn)]" aria-label={t('activity.bell')} />
            )}
          </div>

          <div className="flex shrink-0 items-center gap-0.5">
            {onOpenMobileMenu && (
              <button
                type="button"
                onClick={onOpenMobileMenu}
                aria-label={t('pane.openSidebar')}
                className="text-muted-foreground hover:bg-accent hover:text-foreground flex size-10 items-center justify-center rounded-xl transition-colors"
              >
                <Menu className="size-[18px]" strokeWidth={1.85} />
              </button>
            )}
            {isTerminal && (
              <button
                type="button"
                onClick={onReload}
                aria-label={t('pane.reconnectTerminal')}
                className="text-muted-foreground hover:bg-accent hover:text-foreground flex size-10 items-center justify-center rounded-xl transition-colors"
              >
                <RotateCw className="size-[17px]" strokeWidth={1.85} />
              </button>
            )}
            {onOpenSettings && (
              <button
                type="button"
                onClick={onOpenSettings}
                aria-label={t('app.settings')}
                className="text-muted-foreground hover:bg-accent hover:text-foreground flex size-10 items-center justify-center rounded-xl transition-colors"
              >
                <Settings className="size-[18px]" strokeWidth={1.85} />
              </button>
            )}
          </div>
        </header>
      ) : (
        <header
          data-pane-header=""
          data-focused={focused ? 'true' : undefined}
          onContextMenu={(e) => {
            e.preventDefault()
            setMenuOpen(true)
          }}
          className={cn(
            'flex shrink-0 items-center justify-between gap-2 bg-transparent pr-1 transition-[padding-left] duration-150 select-none',
            compactHeader ? 'h-[30px]' : 'h-[var(--chrome-header-h)]',
            reserveLeftSpacer ? 'pl-[84px]' : 'pl-1.5',
          )}
        >
          {/* Left single-row breadcrumb (draggable to swap tiled panes) */}
          <div
            draggable={canDragSwap && !renaming}
            onDragStart={(e) => {
              if (!canDragSwap || !v21BlockId) return
              e.dataTransfer.setData(DRAG_BLOCK_MIME, v21BlockId)
              e.dataTransfer.effectAllowed = 'move'
            }}
            title={canDragSwap ? t('pane.dragSwapHint') : undefined}
            className={cn(
              'flex min-w-[100px] flex-1 items-center gap-1.5 overflow-hidden rounded-lg px-1 py-0.5 text-[12.5px]',
              canDragSwap && !renaming && 'cursor-grab active:cursor-grabbing',
            )}
          >
            {leadIcon}
            {showDot && <StatusDot state={effState} className="size-2 shrink-0" />}

            {remoteHostLabel ? (
              <span
                title={`${t('pane.remoteHostTooltip', { host: remoteHostLabel })}${!blockReachable ? t('pane.unreachableSuffix') : ''}`}
                className={cn(
                  'inline-flex shrink-0 items-center gap-1 rounded-full px-1.5 py-0.2 font-mono text-[10.5px] font-medium',
                  blockReachable
                    ? 'bg-[var(--info-bg)] text-[var(--info)]'
                    : 'bg-[var(--bad-bg)] text-[var(--bad)]',
                )}
              >
                {blockReachable ? <Server className="size-2.5 shrink-0" /> : <WifiOff className="size-2.5 shrink-0" />}
                <span className="max-w-[84px] truncate">{remoteHostLabel}</span>
              </span>
            ) : (
              nodeLabel && (
                <>
                  <span
                    className="text-muted-foreground/75 hidden shrink-0 items-center gap-1 sm:inline-flex"
                    title={`${nodeLabel} (${nodeIp})`}
                  >
                    <Server className="size-3 shrink-0 opacity-65" />
                    {multiHost && (
                      <span
                        className="size-1.5 shrink-0 rounded-full opacity-80"
                        style={{ background: nodeDotColor(nodeIp) }}
                        aria-hidden
                      />
                    )}
                    <span className="max-w-[76px] truncate">{nodeLabel}</span>
                  </span>
                  <span className="text-muted-foreground/30 hidden shrink-0 sm:inline" aria-hidden>
                    /
                  </span>
                </>
              )
            )}

            {isTerminal && projName && (
              <>
                <button
                  type="button"
                  onClick={(e) => {
                    e.stopPropagation()
                    appStore.openFiles(nodeIp, liveCwd, {
                      split: 'right',
                      sessionId: v21SessionId,
                      anchorBlockId: v21BlockId,
                    })
                  }}
                  title={t('pane.browseFilesTooltip', { path: liveCwd })}
                  className="text-muted-foreground/80 hover:bg-foreground/[0.06] hover:text-foreground inline-flex min-w-0 max-w-[130px] shrink items-center gap-1 rounded-md px-1 py-0.5 font-mono text-[12px] transition-colors cursor-pointer"
                >
                  <Folder className="size-3 shrink-0 opacity-65" />
                  <span className="truncate">{projName}</span>
                </button>
                <span className="text-muted-foreground/30 shrink-0" aria-hidden>
                  /
                </span>
              </>
            )}

            {renaming ? (
              <input
                ref={renameRef}
                value={renameDraft}
                onChange={(e) => setRenameDraft(e.target.value)}
                onBlur={() => void commitRename()}
                onKeyDown={(e) => {
                  if (e.key === 'Enter') {
                    e.preventDefault()
                    void commitRename()
                  } else if (e.key === 'Escape') {
                    e.preventDefault()
                    setRenaming(false)
                  }
                }}
                aria-label={t('pane.renamePanel')}
                className="border-ring bg-background text-foreground h-5.5 min-w-[80px] flex-1 rounded border px-1.5 text-[12px] font-medium outline-none"
              />
            ) : (
              <span
                onDoubleClick={(e) => {
                  if (!canRename) return
                  e.stopPropagation()
                  beginRename()
                }}
                className="text-foreground/95 min-w-[48px] flex-1 truncate font-medium"
                title={canRename ? t('pane.doubleClickRename', { title }) : title}
              >
                {title}
              </span>
            )}

            {bellRinging && (
              <span
                title={t('pane.bellTooltip')}
                className="bg-[var(--warn-bg)] text-[var(--warn)] inline-flex shrink-0 items-center rounded-full p-1"
              >
                <Bell className="kore-bell-pulse size-2.5" />
              </span>
            )}

            {isTerminal && oscStatusLabel && (
              <span
                className={cn(
                  'hidden shrink-0 items-center gap-1 rounded-full px-1.5 py-0.5 text-[10px] font-medium sm:inline-flex',
                  v21ActivityState === 'blocked'
                    ? 'bg-[var(--st-waiting-bg)] text-[var(--st-waiting)]'
                    : v21ActivityState === 'error'
                      ? 'bg-[var(--st-dead-bg)] text-[var(--st-dead)]'
                      : v21ActivityState === 'done'
                        ? 'bg-[var(--st-done-bg)] text-[var(--st-done)]'
                        : 'bg-[var(--st-busy-bg)] text-[var(--st-busy)]',
                )}
              >
                {hasProgress && <ProgressPie progress={progressValue} state={progressState} />}
                <span>{oscStatusLabel}</span>
                {progressValue !== null && <span className="font-mono tabular-nums">{progressValue}%</span>}
              </span>
            )}

            {isTerminal && !oscStatusLabel && hasProgress && (
              <span className="bg-foreground/[0.07] text-muted-foreground hidden shrink-0 items-center gap-1 rounded-full px-1.5 py-0.5 font-mono text-[10px] tabular-nums sm:inline-flex">
                <ProgressPie progress={progressValue} state={progressState} />
                <span>{progressValue !== null ? `${progressValue}%` : '…'}</span>
              </span>
            )}

            {isTerminal && resumeRecords.length > 0 && (
              <span
                title={t('pane.resumeTooltip', { count: resumeRecords.length })}
                className="bg-foreground/[0.06] text-muted-foreground hidden shrink-0 items-center gap-0.5 rounded-full px-1.5 py-0.5 font-mono text-[9.5px] lg:inline-flex"
              >
                <History className="size-2.5 text-[var(--claude)]" />
                <span>{resumeRecords.length}</span>
              </span>
            )}

            {isTerminal && typeof exitCode === 'number' && exitCode !== 0 && (
              <span className="bg-[var(--bad-bg)] text-[var(--bad)] hidden shrink-0 rounded-full px-1.5 py-0.5 font-mono text-[10px] font-medium tabular-nums sm:inline-flex">
                exit {exitCode}
              </span>
            )}

            {isEphemeral ? (
              <span className="ml-1 hidden shrink-0 items-center gap-1 rounded-full bg-emerald-500/12 px-2 py-0.5 text-[10.5px] font-medium text-emerald-600 dark:text-emerald-300/90 xl:inline-flex">
                <span>{t('pane.ephemeral')}</span>
                <span className="opacity-60">· Native PTY</span>
              </span>
            ) : isTerminal ? (
              <span className="text-muted-foreground/50 ml-1 hidden shrink-0 items-center gap-1 font-mono text-[11px] xl:inline-flex">
                <span>{providerDisplayLabel(prog)}</span>
              </span>
            ) : tab.kind === 'files' ? (
              <span className="text-muted-foreground/55 ml-1 hidden shrink-0 items-center gap-1 font-mono text-[10.5px] xl:inline-flex">
                {t('flavor.file')}
              </span>
            ) : tab.kind === 'browser' ? (
              <span className="text-muted-foreground/55 ml-1 hidden shrink-0 items-center gap-1 font-mono text-[10.5px] xl:inline-flex">
                {t('flavor.browser')}
              </span>
            ) : null}
          </div>

          {/* Right ghost controls — Rex pane controls inside Antigravity Onyx chrome */}
          <div className="relative flex shrink-0 items-center gap-0.5" data-pane-layout-controls="">
            {isTerminal && session && (
              <button
                type="button"
                onClick={() => onOpenShare(session)}
                title={t('pane.shareReadOnly')}
                aria-label={t('pane.shareReadOnly')}
                className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground flex size-7 items-center justify-center rounded-full transition-colors cursor-pointer"
              >
                <Share2 className="size-3.5" />
              </button>
            )}
            {isTerminal && (
              <button
                type="button"
                onClick={onReload}
                title={t('pane.reconnectTerminal')}
                aria-label={t('pane.reconnectTerminal')}
                className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground flex size-7 items-center justify-center rounded-full transition-colors cursor-pointer"
              >
                <RotateCw className="size-3.5" />
              </button>
            )}

            {/* More Actions Menu (available for Terminal, Files & Browser panels!) */}
            <div ref={menuRef} className="relative">
              <button
                type="button"
                onClick={() => {
                  setSplitMenuOpen(false)
                  setMenuOpen((v) => !v)
                }}
                title={t('pane.moreActions')}
                aria-label={t('pane.moreActions')}
                aria-expanded={menuOpen}
                className={cn(
                  'flex size-7 items-center justify-center rounded-full transition-colors cursor-pointer',
                  menuOpen
                    ? 'bg-foreground/[0.1] text-foreground'
                    : 'text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground',
                )}
              >
                <MoreHorizontal className="size-3.5" />
              </button>
              {menuOpen && (
                <div
                  role="menu"
                  className="border-border bg-popover text-popover-foreground absolute top-[calc(100%+4px)] right-0 z-50 w-48 rounded-xl border p-1 shadow-xl"
                >
                  {canRename && (
                    <button
                      type="button"
                      role="menuitem"
                      onClick={beginRename}
                      className="hover:bg-[var(--onyx-selected)] flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs transition-colors cursor-pointer"
                    >
                      <Pencil className="size-3.5 text-muted-foreground" />
                      <span>{t('pane.renamePanel')}</span>
                    </button>
                  )}
                  {isTerminal && (
                    <>
                      <button
                        type="button"
                        role="menuitem"
                        onClick={handleClear}
                        className="hover:bg-[var(--onyx-selected)] flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs transition-colors cursor-pointer"
                      >
                        <Eraser className="size-3.5 text-muted-foreground" />
                        <span>{t('pane.clearTerminal')}</span>
                      </button>
                      <button
                        type="button"
                        role="menuitem"
                        onClick={handleReset}
                        className="hover:bg-[var(--onyx-selected)] flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs transition-colors cursor-pointer"
                      >
                        <RotateCcw className="size-3.5 text-muted-foreground" />
                        <span>{t('pane.resetTerminal')}</span>
                      </button>
                    </>
                  )}
                  {v21SessionId && (
                    <>
                      <div className="my-1 h-px bg-border/60" />
                      <button
                        type="button"
                        role="menuitem"
                        onClick={() => handleFloatFlavor('terminal')}
                        className="hover:bg-[var(--onyx-selected)] flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs transition-colors cursor-pointer"
                      >
                        <PlusSquare className="size-3.5 text-muted-foreground" />
                        <span>{t('pane.floatTerminal')}</span>
                      </button>
                      <button
                        type="button"
                        role="menuitem"
                        onClick={() => handleFloatFlavor('file')}
                        className="hover:bg-[var(--onyx-selected)] flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs transition-colors cursor-pointer"
                      >
                        <FolderOpen className="size-3.5 text-[var(--claude)]" />
                        <span>{t('pane.floatFile')}</span>
                      </button>
                      <button
                        type="button"
                        role="menuitem"
                        onClick={() => handleFloatFlavor('browser')}
                        className="hover:bg-[var(--onyx-selected)] flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs transition-colors cursor-pointer"
                      >
                        <Globe className="size-3.5 text-[var(--info)]" />
                        <span>{t('pane.floatBrowser')}</span>
                      </button>
                      {paneCount > 1 && (
                        <button
                          type="button"
                          role="menuitem"
                          onClick={() => {
                            setMenuOpen(false)
                            void appStore.balanceSplits()
                          }}
                          className="hover:bg-[var(--onyx-selected)] flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs transition-colors cursor-pointer"
                        >
                          <Scale className="size-3.5 text-muted-foreground" />
                          <span>{t('pane.balanceSplits')}</span>
                        </button>
                      )}
                      {v21BlockId && (
                        <button
                          type="button"
                          role="menuitem"
                          onClick={() => {
                            setMenuOpen(false)
                            void appStore.detachBlock(v21SessionId, v21BlockId)
                          }}
                          className="hover:bg-[var(--onyx-selected)] flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs transition-colors cursor-pointer"
                        >
                          <Unplug className="size-3.5 text-muted-foreground" />
                          <span>{t('pane.detachPanel')}</span>
                        </button>
                      )}
                    </>
                  )}
                </div>
              )}
            </div>

            <span className="mx-0.5 h-3.5 w-px shrink-0 bg-border/60" aria-hidden />

            {/* Polymorphic Split Flavor Picker (+): Split Right / Down / Float as Terminal, Files, or Browser */}
            <div ref={splitMenuRef} className="relative">
              <button
                type="button"
                onClick={() => {
                  setMenuOpen(false)
                  setSplitMenuOpen((v) => !v)
                }}
                title={t('pane.addPanelMenu')}
                aria-label={t('pane.addPanelMenu')}
                aria-expanded={splitMenuOpen}
                className={cn(
                  'flex size-7 items-center justify-center rounded-full transition-colors cursor-pointer',
                  splitMenuOpen
                    ? 'bg-foreground/[0.1] text-foreground'
                    : 'text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground',
                )}
              >
                <Plus className="size-3.5" />
              </button>
              {splitMenuOpen && (
                <div
                  role="menu"
                  className="border-border bg-popover text-popover-foreground absolute top-[calc(100%+4px)] right-0 z-50 w-52 rounded-xl border p-1.5 shadow-xl"
                >
                  <div className="text-muted-foreground/80 px-2 pt-0.5 pb-1 text-[10px] font-semibold tracking-wide uppercase">
                    {t('pane.splitRightSection')}
                  </div>
                  <div className="grid grid-cols-3 gap-1 pb-1.5">
                    <button
                      type="button"
                      role="menuitem"
                      onClick={() => handleSplitFlavor('right', 'terminal')}
                      className="hover:bg-[var(--onyx-selected)] flex flex-col items-center gap-1 rounded-lg px-1.5 py-1.5 text-[11px] transition-colors cursor-pointer"
                    >
                      <Terminal className="size-3.5 text-foreground" />
                      <span>{t('flavor.terminal')}</span>
                    </button>
                    <button
                      type="button"
                      role="menuitem"
                      onClick={() => handleSplitFlavor('right', 'file')}
                      className="hover:bg-[var(--onyx-selected)] flex flex-col items-center gap-1 rounded-lg px-1.5 py-1.5 text-[11px] transition-colors cursor-pointer"
                    >
                      <FolderOpen className="size-3.5 text-[var(--claude)]" />
                      <span>{t('flavor.file')}</span>
                    </button>
                    <button
                      type="button"
                      role="menuitem"
                      onClick={() => handleSplitFlavor('right', 'browser')}
                      className="hover:bg-[var(--onyx-selected)] flex flex-col items-center gap-1 rounded-lg px-1.5 py-1.5 text-[11px] transition-colors cursor-pointer"
                    >
                      <Globe className="size-3.5 text-[var(--info)]" />
                      <span>{t('flavor.browser')}</span>
                    </button>
                  </div>

                  <div className="my-0.5 h-px bg-border/60" />
                  <div className="text-muted-foreground/80 px-2 pt-1 pb-1 text-[10px] font-semibold tracking-wide uppercase">
                    {t('pane.splitDownSection')}
                  </div>
                  <div className="grid grid-cols-3 gap-1 pb-1.5">
                    <button
                      type="button"
                      role="menuitem"
                      onClick={() => handleSplitFlavor('down', 'terminal')}
                      className="hover:bg-[var(--onyx-selected)] flex flex-col items-center gap-1 rounded-lg px-1.5 py-1.5 text-[11px] transition-colors cursor-pointer"
                    >
                      <Terminal className="size-3.5 text-foreground" />
                      <span>{t('flavor.terminal')}</span>
                    </button>
                    <button
                      type="button"
                      role="menuitem"
                      onClick={() => handleSplitFlavor('down', 'file')}
                      className="hover:bg-[var(--onyx-selected)] flex flex-col items-center gap-1 rounded-lg px-1.5 py-1.5 text-[11px] transition-colors cursor-pointer"
                    >
                      <FolderOpen className="size-3.5 text-[var(--claude)]" />
                      <span>{t('flavor.file')}</span>
                    </button>
                    <button
                      type="button"
                      role="menuitem"
                      onClick={() => handleSplitFlavor('down', 'browser')}
                      className="hover:bg-[var(--onyx-selected)] flex flex-col items-center gap-1 rounded-lg px-1.5 py-1.5 text-[11px] transition-colors cursor-pointer"
                    >
                      <Globe className="size-3.5 text-[var(--info)]" />
                      <span>{t('flavor.browser')}</span>
                    </button>
                  </div>

                  {v21SessionId && (
                    <>
                      <div className="my-0.5 h-px bg-border/60" />
                      <div className="text-muted-foreground/80 px-2 pt-1 pb-1 text-[10px] font-semibold tracking-wide uppercase">
                        {t('pane.floatSection')}
                      </div>
                      <div className="grid grid-cols-3 gap-1">
                        <button
                          type="button"
                          role="menuitem"
                          onClick={() => handleFloatFlavor('terminal')}
                          className="hover:bg-[var(--onyx-selected)] flex flex-col items-center gap-1 rounded-lg px-1.5 py-1.5 text-[11px] transition-colors cursor-pointer"
                        >
                          <Terminal className="size-3.5 text-foreground" />
                          <span>{t('flavor.terminal')}</span>
                        </button>
                        <button
                          type="button"
                          role="menuitem"
                          onClick={() => handleFloatFlavor('file')}
                          className="hover:bg-[var(--onyx-selected)] flex flex-col items-center gap-1 rounded-lg px-1.5 py-1.5 text-[11px] transition-colors cursor-pointer"
                        >
                          <FolderOpen className="size-3.5 text-[var(--claude)]" />
                          <span>{t('flavor.file')}</span>
                        </button>
                        <button
                          type="button"
                          role="menuitem"
                          onClick={() => handleFloatFlavor('browser')}
                          className="hover:bg-[var(--onyx-selected)] flex flex-col items-center gap-1 rounded-lg px-1.5 py-1.5 text-[11px] transition-colors cursor-pointer"
                        >
                          <Globe className="size-3.5 text-[var(--info)]" />
                          <span>{t('flavor.browser')}</span>
                        </button>
                      </div>
                    </>
                  )}
                </div>
              )}
            </div>

            <button
              type="button"
              onClick={() => handleSplitFlavor('right', 'terminal')}
              title={t('pane.splitRight')}
              aria-label={t('pane.splitRightAria')}
              className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground flex size-7 items-center justify-center rounded-full transition-colors cursor-pointer"
            >
              <SplitRightSvg className="size-4" />
            </button>

            <button
              type="button"
              onClick={() => handleSplitFlavor('down', 'terminal')}
              title={t('pane.splitDown')}
              aria-label={t('pane.splitDownAria')}
              className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground flex size-7 items-center justify-center rounded-full transition-colors cursor-pointer"
            >
              <SplitDownSvg className="size-4" />
            </button>

            {v21SessionId && v21BlockId && (
              <button
                type="button"
                onClick={() => {
                  if (v21LayerKind === 'floating') {
                    void appStore.unfloatBlock(v21SessionId, v21BlockId)
                  } else {
                    void appStore.floatBlock(v21SessionId, v21BlockId)
                  }
                }}
                title={v21LayerKind === 'floating' ? t('pane.unfloatPanel') : t('pane.floatPanel')}
                aria-label={v21LayerKind === 'floating' ? t('pane.unfloatPanel') : t('pane.floatPanel')}
                className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground flex size-7 items-center justify-center rounded-full transition-colors cursor-pointer"
              >
                {v21LayerKind === 'floating' ? (
                  <LayoutPanelLeft className="size-3.5" />
                ) : (
                  <PictureInPicture2 className="size-3.5" />
                )}
              </button>
            )}

            {(paneCount > 1 || zoomed) && (
              <button
                type="button"
                onClick={() => {
                  if (v21SessionId && v21BlockId) {
                    void appStore.toggleZoomBlock(v21SessionId, v21BlockId)
                  } else {
                    appStore.toggleZoomPane(tab.id)
                  }
                }}
                title={zoomed ? t('pane.unzoomPanel') : t('pane.zoomPanel')}
                aria-label={zoomed ? t('pane.unzoomPanel') : t('pane.zoomPanel')}
                className={cn(
                  'flex size-7 items-center justify-center rounded-full transition-colors cursor-pointer',
                  zoomed
                    ? 'bg-foreground/[0.1] text-foreground'
                    : 'text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground',
                )}
              >
                {zoomed ? <Minimize2 className="size-3.5" /> : <Maximize2 className="size-3.5" />}
              </button>
            )}

            <button
              type="button"
              onClick={() => {
                if (v21SessionId && v21BlockId) {
                  void appStore.closeBlock(v21SessionId, v21BlockId, true)
                } else {
                  appStore.closePane(tab.id)
                }
              }}
              title={t('pane.closePanel')}
              aria-label={t('pane.closePanelAria')}
              className="text-muted-foreground hover:bg-[var(--bad-bg)] hover:text-[var(--bad)] flex size-7 items-center justify-center rounded-full transition-colors cursor-pointer"
            >
              <X className="size-3.5" />
            </button>
          </div>
        </header>
      )}

      {/* Inset card body */}
      <div
        data-focused={!mobile && paneCount > 1 && focused ? 'true' : undefined}
        className={cn(
          'relative flex min-h-0 flex-1 flex-col overflow-hidden',
          isTerminal ? 'bg-[var(--term-bg)]' : 'bg-card',
          mobile ? 'rounded-none' : 'agy-inset-card rounded-[10px]',
          swapDropTarget && 'ring-2 ring-[var(--claude)]/75',
        )}
      >
        {/* Sleek OSC 9;4 visual progress bar along top edge of card */}
        {hasProgress && (
          <div
            role="progressbar"
            aria-label={t('pane.progressAria')}
            aria-valuenow={progressValue ?? undefined}
            aria-valuemin={0}
            aria-valuemax={100}
            className="pointer-events-none absolute inset-x-0 top-0 z-20 h-[2px] overflow-hidden bg-foreground/[0.08]"
          >
            {progressIndeterminate ? (
              <div className={cn('kore-progress-indeterminate h-full rounded-full', progressBarTone)} />
            ) : (
              <div
                className={cn('h-full transition-[width] duration-200 ease-out', progressBarTone)}
                style={{ width: `${Math.max(2, Math.min(100, progressValue ?? 0))}%` }}
              />
            )}
          </div>
        )}

        <div className="relative min-h-0 flex-1 overflow-hidden">
          {isCustomPanel ? (
            <div className="flex h-full flex-col items-center justify-center gap-2 p-6 text-center text-xs text-muted-foreground">
              <LayoutGrid className="size-7 opacity-40" />
              <div className="font-medium text-foreground">{title}</div>
              <div className="font-mono text-[11px]">
                {t('pane.customPanelDesc', { flavor: v21Flavor || 'custom' })}
              </div>
            </div>
          ) : tab.kind === 'terminal' ? (
            <TerminalPane
              nodeIp={tab.node_ip}
              name={tab.name}
              blockId={v21BlockId || tab.entity_id}
              cwd={liveCwd}
              paneId={tab.id}
              focused={focused}
              visible={visible}
              mobile={mobile}
              reloadKey={reloadKey}
              session={session}
            />
          ) : tab.kind === 'files' ? (
            renderFiles(tab, onPanelConfigChange)
          ) : tab.kind === 'browser' ? (
            renderBrowser(tab, onPanelConfigChange, v21BlockId)
          ) : (
            <div className="flex h-full items-center justify-center">
              <button
                type="button"
                onClick={() => appStore.setMainView('overview')}
                className="border-border bg-card hover:bg-accent text-foreground rounded-lg border px-3 py-1.5 text-xs font-medium transition-colors"
              >
                {t('pane.goOverview')}
              </button>
            </div>
          )}

          {/* Unreachable overlay for federated remote blocks */}
          {!blockReachable && (
            <div
              role="status"
              aria-live="polite"
              className="absolute inset-0 z-30 flex flex-col items-center justify-center gap-2.5 bg-background/80 p-4 text-center backdrop-blur-[3px]"
            >
              <div className="flex size-10 items-center justify-center rounded-full border border-[var(--bad)]/35 bg-[var(--bad-bg)] text-[var(--bad)]">
                <WifiOff className="size-4.5" />
              </div>
              <div className="text-xs font-semibold text-foreground">
                {t('pane.unreachableTitle', { host: remoteHostLabel ? ` ${remoteHostLabel}` : '' })}
              </div>
              <p className="max-w-[260px] text-[11px] leading-relaxed text-muted-foreground">
                {t('pane.unreachableDesc')}
              </p>
              <button
                type="button"
                onClick={() => {
                  onReload()
                  void appStore.syncNow()
                }}
                className="mt-0.5 inline-flex h-7.5 items-center gap-1.5 rounded-full border border-border bg-popover px-3 text-xs font-medium text-foreground transition-colors hover:bg-accent cursor-pointer"
              >
                <RotateCw className="size-3" />
                <span>{t('pane.tryReconnect')}</span>
              </button>
            </div>
          )}
        </div>
      </div>
    </section>
  )
}
