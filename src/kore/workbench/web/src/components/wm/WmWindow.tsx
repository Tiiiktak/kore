import { useEffect, useRef, useState } from 'react'
import {
  ChevronDown,
  Columns2,
  GripVertical,
  LayoutPanelLeft,
  Maximize2,
  MessageSquare,
  Minimize2,
  RotateCw,
  Rows2,
  Terminal,
  X,
} from 'lucide-react'
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover'
import { TerminalView } from '@/components/terminal/TerminalView'
import { ChatView } from '@/components/chat/ChatView'
import { Segmented } from '@/components/Segmented'
import { StatusDot } from '@/components/StatusDot'
import { BrowserView } from './BrowserView'
import { FilesView } from './FilesView'
import { Launcher } from './Launcher'
import { QuickSwitch } from './QuickSwitch'
import { WindowSwitcher } from './WindowSwitcher'
import { ShareMenu } from './ShareMenu'
import { PaneGrid } from './PaneGrid'
import { TmuxStatusBar } from './TmuxStatusBar'
import { KORE_PANE_DRAG_MIME, PaneCard, type PaneDropZone } from './PaneCard'
import { Hint } from '@/components/Hint'
import { useRosterCtx } from '@/lib/roster-context'
import { effectiveState, useSeenVersion } from '@/lib/seen'
import { getSessionPref, sessionPrefKey } from '@/lib/session-prefs'
import { wmStore, winSub, winTitle } from '@/lib/wm/store'
import { WM_MIN_H, WM_MIN_W, type Rect } from '@/lib/wm/tree'
import { cn } from '@/lib/utils'

export interface WmWindowProps {
  rect: Rect
  active: boolean
  mobile?: boolean
  singlePane?: boolean
  zoomed?: boolean
  hidden?: boolean
  isDragSource?: boolean
  dragActive?: boolean
  dropZone?: PaneDropZone | null
  dropMode?: 'move' | 'open'
  onPaneDragStart?: (winId: string) => void
  onPaneDragEnd?: () => void
  onPaneDragOver?: (winId: string, e: React.DragEvent<HTMLDivElement>) => void
  onPaneDrop?: (winId: string, e: React.DragEvent<HTMLDivElement>) => void
}

function ProviderBadge({ provider }: { provider?: string }) {
  if (!provider || provider === 'shell') return null
  const p = provider.toLowerCase()
  const meta =
    p === 'claude'
      ? { label: 'Claude', cls: 'text-[var(--claude)] bg-[var(--claude)]/10' }
      : p === 'agy' || p === 'antigravity'
        ? { label: 'AGY', cls: 'text-[var(--brand)] bg-[var(--brand)]/10' }
        : p === 'codex'
          ? { label: 'Codex', cls: 'text-[var(--ok)] bg-[var(--ok)]/10' }
          : { label: provider.slice(0, 8), cls: 'text-muted-foreground bg-muted' }
  return (
    <span
      className={cn(
        'hidden shrink-0 items-center rounded px-1.5 py-px text-[10px] leading-4 font-medium tracking-tight md:inline-flex',
        meta.cls,
      )}
    >
      {meta.label}
    </span>
  )
}

export function WmWindow({
  rect,
  active,
  mobile = false,
  singlePane = true,
  zoomed = false,
  hidden = false,
  isDragSource = false,
  dragActive = false,
  dropZone = null,
  dropMode = 'move',
  onPaneDragStart,
  onPaneDragEnd,
  onPaneDragOver,
  onPaneDrop,
}: WmWindowProps) {
  useSeenVersion()
  const win = wmStore.get().wins[rect.win]
  const { roster, fetchedAt, refresh } = useRosterCtx()
  const [reloadKey, setReloadKey] = useState(0)
  const [switchOpen, setSwitchOpen] = useState(false)
  const isTerm = win?.type === 'term'
  const isEmpty = isTerm && !win.state.node_ip
  const sessionKey = isTerm && !isEmpty ? `${win.state.node_ip}/${win.state.name}` : ''

  const session =
    isTerm && !isEmpty
      ? roster?.sessions?.find((s) => s.node_ip === win.state.node_ip && s.name === win.state.name)
      : undefined
  const provider = session?.provider || (win?.state.provider as string | undefined)
  const runtime = session?.runtime || (win?.state.runtime as string | undefined) || 'tmux'
  const isStructured = runtime === 'structured'
  const view: 'terminal' | 'chat' = isStructured
    ? 'chat'
    : (win?.state.view as 'terminal' | 'chat' | undefined) ||
      (isTerm && !isEmpty ? getSessionPref(sessionPrefKey(win.state.node_ip, win.state.name)).view : undefined) ||
      session?.default_view ||
      'terminal'

  // Lazy-mount ChatView on first visit and keep both Terminal & Chat mounted via CSS visibility
  // so Terminal <-> Chat switching is 0ms instant with zero reconnect/reload. Reset only when
  // the window targets a different node_ip/name session.
  const [mountedChatKey, setMountedChatKey] = useState<string | null>(
    !isStructured && view === 'chat' && sessionKey ? sessionKey : null,
  )
  if (!sessionKey || isStructured) {
    if (mountedChatKey !== null) setMountedChatKey(null)
  } else if (view === 'chat') {
    if (mountedChatKey !== sessionKey) setMountedChatKey(sessionKey)
  } else if (mountedChatKey !== null && mountedChatKey !== sessionKey) {
    setMountedChatKey(null)
  }
  const chatMounted = !!sessionKey && mountedChatKey === sessionKey

  if (!win) return null

  const canRow = mobile || rect.w >= 2 * WM_MIN_W + 6
  const canCol = mobile || rect.h >= 2 * WM_MIN_H + 6
  const canDragPane = !mobile && !singlePane && !zoomed
  const showChatSurface = isTerm && !isEmpty && (view === 'chat' || isStructured)
  const showTermSurface = isTerm && !isEmpty && !isStructured && view === 'terminal'
  const visible = wmStore.visibleSessionKeys()
  const sessionState = session ? effectiveState(session, visible, fetchedAt) : undefined
  const effectiveActive = active && !hidden

  // tmux-style status bar (session name + window tabs + clock). Rendered INSIDE the terminal
  // subtree — above the mobile key row, not below it — so the key row stays pinned to the
  // bottom edge / soft keyboard. Kept mounted while ChatView overlays it so xterm never refits.
  const statusBar =
    isTerm && !isEmpty && !isStructured && runtime !== 'native-pty' ? (
      <TmuxStatusBar winId={rect.win} nodeIp={win.state.node_ip} name={win.state.name} label={winTitle(win)} window={win.state.window} />
    ) : null

  const surfaceClassName = showChatSurface
    ? 'bg-chat-canvas'
    : showTermSurface
      ? 'bg-[var(--term-bg)]'
      : 'bg-card'

  const openSideTerminal =
    isTerm && !isEmpty && !isStructured && view === 'chat'
      ? () => {
          wmStore.splitWinWith(rect.win, 'row', 'after', {
            node_ip: win.state.node_ip,
            name: win.state.name,
            writable: session ? session.writable : !!win.state.writable,
            label: win.state.label,
            node: win.state.node,
            provider,
            runtime,
            view: 'terminal',
          })
        }
      : undefined

  return (
    <PaneCard
      active={effectiveActive}
      singlePane={singlePane}
      zoomed={zoomed}
      isDragSource={isDragSource}
      dropZone={hidden ? null : dropZone}
      dropMode={dropMode}
      surfaceClassName={surfaceClassName}
      className={cn(
        'absolute',
        mobile && 'rounded-none border-0',
        hidden ? 'invisible pointer-events-none z-0' : 'z-10',
      )}
      style={{ left: rect.x, top: rect.y, width: rect.w, height: rect.h }}
      onPointerDownCapture={() => !hidden && wmStore.focus(rect.win)}
      onDragOver={(e) => onPaneDragOver?.(rect.win, e)}
      onDrop={(e) => onPaneDrop?.(rect.win, e)}
    >
      {/* sleek single 34px header bar */}
      <div
        draggable={canDragPane}
        onDragStart={(e) => {
          if (!canDragPane) return
          const target = e.target as HTMLElement | null
          if (target?.closest('input, textarea')) {
            e.preventDefault()
            return
          }
          e.dataTransfer.setData(KORE_PANE_DRAG_MIME, rect.win)
          e.dataTransfer.effectAllowed = 'move'
          onPaneDragStart?.(rect.win)
        }}
        onDragEnd={() => onPaneDragEnd?.()}
        className={cn(
          'group/pane-hdr flex h-[34px] shrink-0 items-center gap-1 border-b pr-1.5 pl-1.5 select-none',
          showTermSurface
            ? 'bg-card border-border/75'
            : 'border-border/55 bg-transparent',
        )}
      >
        {canDragPane && (
          <span
            className="text-muted-foreground/45 group-hover/pane-hdr:text-muted-foreground -ml-0.5 flex size-5 shrink-0 cursor-grab items-center justify-center rounded opacity-0 transition-opacity group-hover/pane-hdr:opacity-100 active:cursor-grabbing"
            title="拖拽移动或分屏"
            aria-hidden="true"
          >
            <GripVertical className="size-3.5" />
          </span>
        )}

        <div className="mr-auto flex min-w-0 items-center gap-1.5">
          <Popover open={switchOpen} onOpenChange={setSwitchOpen}>
            <PopoverTrigger asChild>
              <button
                className="hover:bg-foreground/[0.06] aria-expanded:bg-foreground/[0.08] flex h-6 min-w-0 items-center gap-1.5 rounded-md pr-1.5 pl-1.5 text-left transition-colors"
                title="切换这个窗口的内容"
              >
                {sessionState && <StatusDot state={sessionState} />}
                <span className="text-foreground min-w-0 truncate text-[13px] font-medium tracking-[-0.01em]">
                  {winTitle(win)}
                </span>
                {winSub(win) && (
                  <span className="text-muted-foreground/75 hidden shrink-0 items-center gap-1 text-[11.5px] font-normal sm:inline-flex">
                    <span aria-hidden>·</span>
                    <span className="max-w-[92px] truncate">{winSub(win)}</span>
                  </span>
                )}
                <ChevronDown
                  className={cn(
                    'text-muted-foreground/70 size-3 shrink-0 transition-opacity',
                    effectiveActive || switchOpen ? 'opacity-100' : 'opacity-0 group-hover/pane-hdr:opacity-100',
                  )}
                />
              </button>
            </PopoverTrigger>
            <PopoverContent align="start" className="w-[340px]">
              <QuickSwitch winId={rect.win} onPicked={() => setSwitchOpen(false)} />
            </PopoverContent>
          </Popover>

          {isTerm && !isEmpty && <ProviderBadge provider={provider} />}
        </div>

        <div className="flex shrink-0 items-center gap-0.5">
          {isTerm && !isEmpty && (
            isStructured ? (
              <span className="bg-muted/80 text-muted-foreground shrink-0 rounded-md px-1.5 py-0.5 text-[11px] font-medium">
                原生对话
              </span>
            ) : (
              <Segmented
                size="xs"
                ariaLabel="切换终端或会话视图"
                value={view}
                onChange={(nextView) => wmStore.setWinView(rect.win, nextView)}
                options={[
                  {
                    value: 'terminal',
                    title: '终端视图',
                    label: (
                      <>
                        <Terminal className="size-3" />
                        <span className="hidden sm:inline">终端</span>
                      </>
                    ),
                  },
                  {
                    value: 'chat',
                    title: '会话视图',
                    label: (
                      <>
                        <MessageSquare className="size-3" />
                        <span className="hidden sm:inline">会话</span>
                      </>
                    ),
                  },
                ]}
              />
            )
          )}
          {isTerm && !isEmpty && view !== 'chat' && runtime === 'tmux' && (
            <WindowSwitcher
              nodeIp={win.state.node_ip}
              name={win.state.name}
              winId={rect.win}
              current={win.state.window}
              currentPane={win.state.pane}
            />
          )}
          {isTerm && !isEmpty && <ShareMenu nodeIp={win.state.node_ip} name={win.state.name} />}
          {isTerm && !isEmpty && view !== 'chat' && (
            <Hint label="重连">
              <button
                onClick={() => setReloadKey((k) => k + 1)}
                className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground flex size-6 items-center justify-center rounded-md transition-colors"
                aria-label="重连终端"
              >
                <RotateCw className="size-3.5" />
              </button>
            </Hint>
          )}
          {!mobile && !singlePane && (
            <Hint label={zoomed ? '还原分屏' : '最大化窗口'}>
              <button
                onClick={() => wmStore.toggleZoom(rect.win)}
                className={cn(
                  'flex size-6 items-center justify-center rounded-md transition-colors',
                  zoomed
                    ? 'bg-accent text-foreground'
                    : 'text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground',
                )}
                aria-label={zoomed ? '还原分屏' : '最大化窗口'}
              >
                {zoomed ? <Minimize2 className="size-3.5" /> : <Maximize2 className="size-3.5" />}
              </button>
            </Hint>
          )}
          <SplitMenu winId={rect.win} canRow={canRow} canCol={canCol} onSideTerminal={openSideTerminal} />
          <button
            onClick={() => wmStore.close(rect.win)}
            className="text-muted-foreground hover:bg-[var(--bad-bg)] hover:text-[var(--bad)] flex size-6 items-center justify-center rounded-md transition-colors"
            aria-label="关闭窗口"
          >
            <X className="size-3.5" />
          </button>
        </div>
      </div>

      {/* body */}
      <div className="relative min-h-0 flex-1">
        {isEmpty ? (
          <Launcher winId={rect.win} />
        ) : isTerm && isStructured ? (
          <ChatView
            nodeIp={win.state.node_ip}
            name={win.state.name}
            writable={session ? session.writable : !!win.state.writable}
            provider={provider}
            runtime={runtime}
            pane={session?.pane_id}
            active={effectiveActive}
            visible={!hidden}
            onSwitchToTerminal={() => wmStore.setWinView(rect.win, 'terminal')}
            onHandoffComplete={(newName) => {
              refresh()
              wmStore.openSession({
                node_ip: win.state.node_ip,
                name: newName,
                writable: true,
                node: win.state.node,
                view: 'chat',
              })
            }}
          />
        ) : isTerm ? (
          <>
            <div className={cn('absolute inset-0', view === 'chat' ? 'invisible pointer-events-none z-0' : 'visible z-10')}>
              {win.state.window != null && win.state.pane == null ? (
                // A window is selected without pinning one pane → mirror the whole window (all panes
                // laid out by tmux geometry). reloadKey remounts via key.
                <PaneGrid
                  key={reloadKey}
                  winId={rect.win}
                  nodeIp={win.state.node_ip}
                  name={win.state.name}
                  window={win.state.window}
                  writable={win.state.writable}
                  focused={effectiveActive && view === 'terminal'}
                  mobile={mobile}
                  statusBar={statusBar}
                />
              ) : (
                <TerminalView
                  nodeIp={win.state.node_ip}
                  name={win.state.name}
                  writable={win.state.writable}
                  winId={rect.win}
                  window={win.state.window}
                  pane={win.state.pane}
                  focused={effectiveActive && view === 'terminal'}
                  mobile={mobile}
                  reloadKey={reloadKey}
                  statusBar={statusBar}
                />
              )}
            </div>
            {(chatMounted || view === 'chat') && (
              <div className={cn('absolute inset-0', view === 'chat' ? 'visible z-10' : 'invisible pointer-events-none z-0')}>
                <ChatView
                  nodeIp={win.state.node_ip}
                  name={win.state.name}
                  writable={session ? session.writable : !!win.state.writable}
                  provider={provider}
                  runtime={runtime}
                  pane={session?.pane_id}
                  active={effectiveActive && view === 'chat'}
                  visible={!hidden && view === 'chat'}
                  onSwitchToTerminal={() => wmStore.setWinView(rect.win, 'terminal')}
                  onHandoffComplete={(newName) => {
                    refresh()
                    wmStore.openSession({
                      node_ip: win.state.node_ip,
                      name: newName,
                      writable: true,
                      node: win.state.node,
                      view: 'chat',
                    })
                  }}
                />
              </div>
            )}
          </>
        ) : win.type === 'web' ? (
          <BrowserView winId={rect.win} url={win.state.url} />
        ) : (
          <FilesView
            winId={rect.win}
            nodeIp={win.state.node_ip}
            root={win.state.root}
            path={win.state.path}
            nodeName={win.state.nodeName}
            mobile={mobile}
          />
        )}
        {/* Transparent drag shield during Kore pane/session drags so iframes/xterm never swallow dragover/drop */}
        {dragActive && !hidden && <div className="absolute inset-0 z-30" aria-hidden="true" />}
      </div>
    </PaneCard>
  )
}

// Side-by-side ("并排") a new dashboard window next to this one — a web-layout split, distinct from
// a tmux pane split (分屏). Opens on hover (mouse) AND on click / Enter (keyboard, touch); closes on
// pick, outside press, Esc or pointer leave. The wrapper's `pt-1` bridges the gap so hover holds.
function SplitMenu({
  winId,
  canRow,
  canCol,
  onSideTerminal,
}: {
  winId: string
  canRow: boolean
  canCol: boolean
  onSideTerminal?: () => void
}) {
  const [open, setOpen] = useState(false)
  const ref = useRef<HTMLDivElement>(null)
  const leaveT = useRef<ReturnType<typeof setTimeout> | null>(null)
  // hover already opened it → the click that follows must not toggle it shut
  const byHover = useRef(false)

  useEffect(() => {
    if (!open) return
    const onDown = (e: PointerEvent) => !ref.current?.contains(e.target as Node) && setOpen(false)
    const onKey = (e: KeyboardEvent) => e.key === 'Escape' && setOpen(false)
    document.addEventListener('pointerdown', onDown)
    document.addEventListener('keydown', onKey)
    return () => {
      document.removeEventListener('pointerdown', onDown)
      document.removeEventListener('keydown', onKey)
    }
  }, [open])

  const pick = (dir: 'row' | 'col') => {
    setOpen(false)
    wmStore.split(winId, dir)
  }
  const item =
    'hover:bg-accent focus-visible:bg-accent flex items-center gap-1.5 rounded-md px-2 py-1 text-sm whitespace-nowrap outline-none disabled:pointer-events-none disabled:opacity-50'

  return (
    <div
      ref={ref}
      className="relative"
      onPointerEnter={(e) => {
        if (e.pointerType !== 'mouse') return
        if (leaveT.current) clearTimeout(leaveT.current)
        if (!open) byHover.current = true
        setOpen(true)
      }}
      onPointerLeave={(e) => {
        if (e.pointerType !== 'mouse') return
        leaveT.current = setTimeout(() => {
          byHover.current = false
          setOpen(false)
        }, 120)
      }}
    >
      {/* no hover hint: hovering already opens the self-labelled menu */}
      <button
        onClick={() => {
          const keep = byHover.current
          byHover.current = false
          setOpen((v) => keep || !v)
        }}
        aria-label="并排窗口"
        aria-haspopup="menu"
        aria-expanded={open}
        className={cn(
          'text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground flex size-6 items-center justify-center rounded-md transition-colors',
          open && 'bg-foreground/[0.08] text-foreground',
        )}
      >
        <LayoutPanelLeft className="size-3.5" />
      </button>
      <div
        role="menu"
        className={cn(
          'absolute top-full right-0 z-20 pt-1 transition-[opacity,transform] duration-150',
          open ? 'visible translate-y-0 opacity-100' : 'invisible -translate-y-1 opacity-0',
        )}
      >
        <div className="bg-popover ring-foreground/10 flex flex-col gap-0.5 rounded-lg p-1 shadow-md ring-1">
          <button role="menuitem" disabled={!canRow} onClick={() => pick('row')} className={item}>
            <Columns2 className="size-4" /> 左右并排
          </button>
          <button role="menuitem" disabled={!canCol} onClick={() => pick('col')} className={item}>
            <Rows2 className="size-4" /> 上下并排
          </button>
          {onSideTerminal && (
            <>
              <div className="bg-border my-0.5 h-px" />
              <button
                role="menuitem"
                disabled={!canRow}
                onClick={() => {
                  setOpen(false)
                  onSideTerminal()
                }}
                className={item}
              >
                <Terminal className="size-4" /> 并排终端
              </button>
            </>
          )}
        </div>
      </div>
    </div>
  )
}
