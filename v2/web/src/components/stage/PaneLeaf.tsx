import {
  ArrowLeft,
  FileCode,
  Folder,
  Globe,
  LayoutGrid,
  LayoutPanelLeft,
  Maximize2,
  Menu,
  Minimize2,
  PictureInPicture2,
  RotateCw,
  Server,
  Settings,
  Share2,
  X,
} from 'lucide-react'
import type { BlockRuntimeMeta } from '@/core/objectModel'
import { appStore } from '@/core/store'
import type { ActivityRecord, PaneTab, SessionBlock } from '@/core/types'
import { cn } from '@/core/utils'
import { TerminalPane } from '@/terminal/TerminalPane'
import { ProgramIcon } from '@/components/icons/ProgramIcon'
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
  blockMeta,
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
  blockMeta?: BlockRuntimeMeta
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
  onOpenMobileMenu?: () => void
  onOpenSettings?: () => void
  onOpenShare: (s: SessionBlock) => void
  renderFiles: (tab: Extract<PaneTab, { kind: 'files' }>) => React.ReactNode
  renderBrowser: (tab: Extract<PaneTab, { kind: 'browser' }>) => React.ReactNode
}) {
  const isTerminal = tab.kind === 'terminal'
  const nodeIp = 'node_ip' in tab ? tab.node_ip || '' : ''
  const nodeLabel = nodeIp ? appStore.nodeLabel(nodeIp) : ''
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
  const progressValue =
    blockMeta?.primaryStatus?.progress ??
    blockMeta?.progress?.progress ??
    null
  const progressIndeterminate = blockMeta?.progress?.state === 'indeterminate'
  const exitCode = blockMeta?.lastExit?.exit_code ?? blockMeta?.semanticPrompt?.exitCode
  const oscStatusLabel =
    v21ActivityState === 'blocked'
      ? `等待${blockMeta?.primaryStatus?.kind && blockMeta.primaryStatus.kind !== 'none' ? ` · ${blockMeta.primaryStatus.kind}` : ''}`
      : v21ActivityState === 'error'
        ? '错误'
        : v21ActivityState === 'done'
          ? '完成'
          : v21ActivityState === 'working'
            ? '运行中'
            : null

  const title = isTerminal
    ? blockMeta?.title?.trim() ||
      (session
        ? humanSessionTitle(session, appStore.sessionTitle(session))
        : tab.label || shortCwd(tab.cwd) || 'Terminal')
    : tab.kind === 'files'
      ? tab.selectedFile
        ? basenameOf(tab.selectedFile)
        : basenameOf(tab.path) || '文件'
      : tab.kind === 'browser'
        ? tab.url || '浏览器预览'
        : '集群总览'

  const leadIcon = isTerminal ? (
    <ProgramIcon program={prog} size="xs" />
  ) : tab.kind === 'files' ? (
    tab.selectedFile ? (
      <FileCode className="size-3.5 shrink-0 text-[var(--info)]" />
    ) : (
      <Folder className="size-3.5 shrink-0 text-[var(--info)]" />
    )
  ) : tab.kind === 'browser' ? (
    <Globe className="size-3.5 shrink-0 text-[var(--info)]" />
  ) : (
    <LayoutGrid className="size-3.5 shrink-0 text-[var(--brand)]" />
  )

  return (
    <section
      data-pane-card=""
      data-active-pane={focused ? '' : undefined}
      data-single-pane={paneCount <= 1 ? '' : undefined}
      data-pane-zoomed={zoomed ? '' : undefined}
      onPointerDownCapture={() => {
        if (focused) return
        if (v21SessionId && v21BlockId) void appStore.focusBlock(v21SessionId, v21BlockId)
        else appStore.focusPane(tab.id)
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
            {leadIcon}
            {showDot && <StatusDot state={effState} className="size-2 shrink-0" />}
            <span className="text-foreground min-w-0 truncate text-[15.5px] font-medium" title={title}>
              {title}
            </span>
          </div>

          <div className="flex shrink-0 items-center gap-0.5">
            {onOpenMobileMenu && (
              <button
                type="button"
                onClick={onOpenMobileMenu}
                aria-label="打开工作区侧栏"
                className="text-muted-foreground hover:bg-accent hover:text-foreground flex size-9 items-center justify-center rounded-xl transition-colors"
              >
                <Menu className="size-[18px]" strokeWidth={1.85} />
              </button>
            )}
            {isTerminal && (
              <button
                type="button"
                onClick={onReload}
                aria-label="重连终端"
                className="text-muted-foreground hover:bg-accent hover:text-foreground flex size-9 items-center justify-center rounded-xl transition-colors"
              >
                <RotateCw className="size-[17px]" strokeWidth={1.85} />
              </button>
            )}
            {onOpenSettings && (
              <button
                type="button"
                onClick={onOpenSettings}
                aria-label="设置"
                className="text-muted-foreground hover:bg-accent hover:text-foreground flex size-9 items-center justify-center rounded-xl transition-colors"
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
          className={cn(
            'flex shrink-0 items-center justify-between gap-2 bg-transparent pr-1 transition-[padding-left] duration-150 select-none',
            compactHeader ? 'h-[30px]' : 'h-[var(--chrome-header-h)]',
            reserveLeftSpacer ? 'pl-[84px]' : 'pl-1.5',
          )}
        >
          {/* Left single-row breadcrumb */}
          <div className="flex min-w-[100px] flex-1 items-center gap-1.5 overflow-hidden rounded-lg px-1 py-0.5 text-[12.5px]">
            {leadIcon}
            {showDot && <StatusDot state={effState} className="size-2 shrink-0" />}

            {nodeLabel && (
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
            )}

            {isTerminal && projName && (
              <>
                <button
                  type="button"
                  onClick={(e) => {
                    e.stopPropagation()
                    if (nodeIp) appStore.openFiles(nodeIp, liveCwd, { split: 'right' })
                  }}
                  title={`浏览项目文件 · ${liveCwd}`}
                  className="text-muted-foreground/80 hover:bg-foreground/[0.06] hover:text-foreground inline-flex min-w-0 max-w-[130px] shrink items-center gap-1 rounded-md px-1 py-0.5 font-mono text-[12px] transition-colors"
                >
                  <Folder className="size-3 shrink-0 opacity-65" />
                  <span className="truncate">{projName}</span>
                </button>
                <span className="text-muted-foreground/30 shrink-0" aria-hidden>
                  /
                </span>
              </>
            )}

            <span className="text-foreground/95 min-w-[48px] flex-1 truncate font-medium" title={title}>
              {title}
            </span>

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
                <span>{oscStatusLabel}</span>
                {progressValue !== null && <span className="font-mono tabular-nums">{progressValue}%</span>}
              </span>
            )}

            {isTerminal && !oscStatusLabel && (progressValue !== null || progressIndeterminate) && (
              <span className="bg-foreground/[0.07] text-muted-foreground hidden shrink-0 items-center gap-1 rounded-full px-1.5 py-0.5 font-mono text-[10px] tabular-nums sm:inline-flex">
                {progressValue !== null ? `${progressValue}%` : '…'}
              </span>
            )}

            {isTerminal && typeof exitCode === 'number' && exitCode !== 0 && (
              <span className="bg-[var(--bad-bg)] text-[var(--bad)] hidden shrink-0 rounded-full px-1.5 py-0.5 font-mono text-[10px] font-medium tabular-nums sm:inline-flex">
                exit {exitCode}
              </span>
            )}

            {isEphemeral ? (
              <span className="ml-1 hidden shrink-0 items-center gap-1 rounded-full bg-emerald-500/12 px-2 py-0.5 text-[10.5px] font-medium text-emerald-600 dark:text-emerald-300/90 xl:inline-flex">
                <span>临时终端</span>
                <span className="opacity-60">· Native PTY</span>
              </span>
            ) : isTerminal ? (
              <span className="text-muted-foreground/50 ml-1 hidden shrink-0 items-center gap-1 font-mono text-[11px] xl:inline-flex">
                <span>{providerDisplayLabel(prog)}</span>
                <span className="opacity-50">·</span>
                <span>Native PTY</span>
              </span>
            ) : null}
          </div>

          {/* Right ghost controls — Rex's 5 pane controls inside Antigravity Onyx chrome */}
          <div className="flex shrink-0 items-center gap-0.5" data-pane-layout-controls="">
            {isTerminal && session && (
              <button
                type="button"
                onClick={() => onOpenShare(session)}
                title="分享只读链接"
                aria-label="分享只读链接"
                className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground flex size-7 items-center justify-center rounded-full transition-colors"
              >
                <Share2 className="size-3.5" />
              </button>
            )}
            {isTerminal && (
              <button
                type="button"
                onClick={onReload}
                title="重连终端"
                aria-label="重连终端"
                className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground flex size-7 items-center justify-center rounded-full transition-colors"
              >
                <RotateCw className="size-3.5" />
              </button>
            )}
            {isTerminal && <span className="mx-0.5 h-3.5 w-px shrink-0 bg-border/60" aria-hidden />}

            <button
              type="button"
              onClick={() => {
                if (v21SessionId && v21BlockId) {
                  void appStore.splitPane('horizontal', v21BlockId, { cwd: liveCwd || undefined })
                } else {
                  void appStore.launchTerminal({
                    node_ip: nodeIp || undefined,
                    cwd: liveCwd || '~',
                    split: 'right',
                  })
                }
              }}
              title="向右分屏 (⌘D)"
              aria-label="向右分屏"
              className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground flex size-7 items-center justify-center rounded-full transition-colors"
            >
              <SplitRightSvg className="size-4" />
            </button>

            <button
              type="button"
              onClick={() => {
                if (v21SessionId && v21BlockId) {
                  void appStore.splitPane('vertical', v21BlockId, { cwd: liveCwd || undefined })
                } else {
                  void appStore.launchTerminal({
                    node_ip: nodeIp || undefined,
                    cwd: liveCwd || '~',
                    split: 'down',
                  })
                }
              }}
              title="向下分屏 (⇧⌘D)"
              aria-label="向下分屏"
              className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground flex size-7 items-center justify-center rounded-full transition-colors"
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
                title={v21LayerKind === 'floating' ? '取消浮动并停靠' : '浮动为独立窗口'}
                aria-label={v21LayerKind === 'floating' ? '取消浮动' : '浮动窗口'}
                className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground flex size-7 items-center justify-center rounded-full transition-colors"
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
                title={zoomed ? '还原分屏 (⇧⌘↩)' : '最大化面板 (⇧⌘↩)'}
                aria-label={zoomed ? '还原分屏' : '最大化面板'}
                className={cn(
                  'flex size-7 items-center justify-center rounded-full transition-colors',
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
              title="关闭面板 (⌘W)"
              aria-label="关闭面板"
              className="text-muted-foreground hover:bg-[var(--bad-bg)] hover:text-[var(--bad)] flex size-7 items-center justify-center rounded-full transition-colors"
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
        )}
      >
        <div className="relative min-h-0 flex-1 overflow-hidden">
          {tab.kind === 'terminal' ? (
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
            renderFiles(tab)
          ) : tab.kind === 'browser' ? (
            renderBrowser(tab)
          ) : (
            <div className="flex h-full items-center justify-center">
              <button
                type="button"
                onClick={() => appStore.setMainView('overview')}
                className="border-border bg-card hover:bg-accent text-foreground rounded-lg border px-3 py-1.5 text-xs font-medium transition-colors"
              >
                前往集群总览
              </button>
            </div>
          )}
        </div>
      </div>
    </section>
  )
}
