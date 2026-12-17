// REX-46: Floating Panes Overlay with viewport-clamped pointer drag/resize,
// bounded z-index (31..38), semantic surface theming, and 4-corner draggable capsules.

import { useEffect, useMemo, useRef, useState } from 'react'
import {
  Dock,
  Maximize2,
  MessageSquare,
  Minimize2,
  Terminal,
  X,
} from 'lucide-react'
import { ChatView } from '@/components/chat/ChatView'
import { TerminalView } from '@/components/terminal/TerminalView'
import { BrowserView } from '@/components/wm/BrowserView'
import { FilesView } from '@/components/wm/FilesView'
import { useIsMobile } from '@/hooks/useIsMobile'
import {
  formatChordForDisplay,
  formatCommandShortcut,
  useKeybindings,
} from '@/lib/keybindings'
import {
  effectiveSessionProgram,
  effectiveSessionProvider,
  emptyLabels,
  sessionSupportsChatToggle,
} from '@/lib/kore'
import { paneStore, tabTitle, usePaneState } from '@/lib/pane/store'
import type { FloatingCorner, FloatingPaneItem } from '@/lib/pane/types'
import { useRosterCtx } from '@/lib/roster-context'
import { cn } from '@/lib/utils'
import { ProgramIcon } from './ProgramIcon'

interface Rect {
  x: number
  y: number
  w: number
  h: number
}

function clampFloatingRect(
  x: number,
  y: number,
  w: number,
  h: number,
  vw: number,
  vh: number,
): Rect {
  const margin = 8
  const maxW = Math.max(240, vw - margin * 2)
  const maxH = Math.max(180, vh - margin * 2)
  const minW = Math.min(320, maxW)
  const minH = Math.min(220, maxH)
  const cw = Math.max(minW, Math.min(maxW, Math.round(w)))
  const ch = Math.max(minH, Math.min(maxH, Math.round(h)))
  // Keep the entire header (including Dock/Minimize/Close X on right edge) inside viewport
  const cx = Math.max(margin, Math.min(Math.max(margin, vw - cw - margin), Math.round(x)))
  const cy = Math.max(margin, Math.min(Math.max(margin, vh - ch - margin), Math.round(y)))
  return { x: cx, y: cy, w: cw, h: ch }
}

function cornerPositionClass(corner: FloatingCorner): string {
  switch (corner) {
    case 'top-left':
      return 'top-12 left-4 items-start'
    case 'top-right':
      return 'top-12 right-4 items-end'
    case 'bottom-left':
      return 'bottom-4 left-4 items-start'
    case 'bottom-right':
      return 'bottom-4 right-4 items-end'
  }
}

function detectNearestCorner(x: number, y: number): FloatingCorner {
  const vw = typeof window !== 'undefined' ? window.innerWidth : 1280
  const vh = typeof window !== 'undefined' ? window.innerHeight : 800
  const left = x < vw / 2
  const top = y < vh / 2
  if (top && left) return 'top-left'
  if (top && !left) return 'top-right'
  if (!top && left) return 'bottom-left'
  return 'bottom-right'
}

function FloatingPaneWindow({
  item,
  boundedZ,
  viewport,
  isMobile,
}: {
  item: FloatingPaneItem
  boundedZ: number
  viewport: { vw: number; vh: number }
  isMobile: boolean
}) {
  const { roster } = useRosterCtx()
  useKeybindings()
  const prefix = roster?.prefix || 'kore-'
  const labels = roster?.labels || emptyLabels
  const [dragging, setDragging] = useState<'move' | 'resize' | null>(null)
  const [draftRect, setDraftRect] = useState<Rect | null>(null)
  const [focused, setFocused] = useState(false)
  const winRef = useRef<HTMLDivElement>(null)
  const startRef = useRef({ px: 0, py: 0, x: 0, y: 0, w: 0, h: 0 })
  const latestDraftRef = useRef<Rect | null>(null)

  const clampedBase = clampFloatingRect(
    item.x,
    item.y,
    item.w,
    item.h,
    viewport.vw,
    viewport.vh,
  )
  const activeRect = draftRect ?? clampedBase

  useEffect(() => {
    if (!focused) return
    const onOutsidePointerDown = (e: PointerEvent) => {
      if (winRef.current && !winRef.current.contains(e.target as Node | null)) {
        setFocused(false)
      }
    }
    window.addEventListener('pointerdown', onOutsidePointerDown, true)
    return () => window.removeEventListener('pointerdown', onOutsidePointerDown, true)
  }, [focused])

  useEffect(() => {
    if (!dragging) return
    const onMove = (e: PointerEvent) => {
      const dx = e.clientX - startRef.current.px
      const dy = e.clientY - startRef.current.py
      const vw = window.innerWidth
      const vh = window.innerHeight
      let next: Rect
      if (dragging === 'move') {
        next = clampFloatingRect(
          startRef.current.x + dx,
          startRef.current.y + dy,
          startRef.current.w,
          startRef.current.h,
          vw,
          vh,
        )
      } else {
        const margin = 8
        const maxW = Math.max(240, vw - startRef.current.x - margin)
        const maxH = Math.max(180, vh - startRef.current.y - margin)
        const minW = Math.min(320, maxW)
        const minH = Math.min(220, maxH)
        const nw = Math.max(minW, Math.min(maxW, Math.round(startRef.current.w + dx)))
        const nh = Math.max(minH, Math.min(maxH, Math.round(startRef.current.h + dy)))
        next = clampFloatingRect(startRef.current.x, startRef.current.y, nw, nh, vw, vh)
      }
      latestDraftRef.current = next
      setDraftRect(next)
    }
    const finish = () => {
      const committed = latestDraftRef.current
      latestDraftRef.current = null
      setDragging(null)
      setDraftRect(null)
      if (committed) {
        paneStore.updateFloatingPane(item.id, committed)
      }
    }
    window.addEventListener('pointermove', onMove)
    window.addEventListener('pointerup', finish)
    window.addEventListener('pointercancel', finish)
    window.addEventListener('blur', finish)
    return () => {
      window.removeEventListener('pointermove', onMove)
      window.removeEventListener('pointerup', finish)
      window.removeEventListener('pointercancel', finish)
      window.removeEventListener('blur', finish)
    }
  }, [dragging, item.id])

  const sessionTab =
    item.tab.kind === 'chat' || item.tab.kind === 'terminal' ? item.tab : null
  const liveSession = sessionTab
    ? roster?.sessions?.find(
        (s) => s.node_ip === sessionTab.node_ip && s.name === sessionTab.name,
      )
    : undefined
  const effectiveProvider = liveSession
    ? effectiveSessionProvider(liveSession)
    : sessionTab?.provider
  const effectiveRuntime = liveSession?.runtime || sessionTab?.runtime
  const effectiveWritable = liveSession ? liveSession.writable : Boolean(sessionTab?.writable)
  const canToggleMode =
    sessionTab !== null &&
    effectiveRuntime !== 'structured' &&
    sessionSupportsChatToggle(liveSession, effectiveProvider)

  const toggleFloatingMode = (nextKind: 'chat' | 'terminal') => {
    if (!sessionTab || sessionTab.kind === nextKind) return
    paneStore.updateFloatingPane(item.id, {
      tab:
        nextKind === 'chat'
          ? {
              id: sessionTab.id,
              kind: 'chat',
              node_ip: sessionTab.node_ip,
              name: sessionTab.name,
              writable: effectiveWritable,
              label: sessionTab.label,
              node: sessionTab.node,
              provider: effectiveProvider,
              runtime: effectiveRuntime,
              chatCapable: canToggleMode,
              cwd: sessionTab.cwd,
            }
          : {
              id: sessionTab.id,
              kind: 'terminal',
              node_ip: sessionTab.node_ip,
              name: sessionTab.name,
              writable: effectiveWritable,
              label: sessionTab.label,
              node: sessionTab.node,
              provider: effectiveProvider,
              runtime: effectiveRuntime,
              chatCapable: canToggleMode,
              cwd: sessionTab.cwd,
            },
    })
  }

  const requestCloseFloating = () => {
    window.dispatchEvent(
      new CustomEvent('kore:request-close-floating', { detail: { floatingId: item.id } }),
    )
  }

  const title = tabTitle(item.tab, labels, prefix)
  const program = sessionTab
    ? liveSession
      ? effectiveSessionProgram(liveSession)
      : effectiveProvider || sessionTab.name
    : item.tab.kind

  const bodyBgCls =
    item.tab.kind === 'terminal'
      ? 'bg-[var(--term-bg)]'
      : item.tab.kind === 'chat'
        ? 'bg-chat-canvas'
        : 'bg-card'

  const minShortcut =
    formatCommandShortcut('pane.float.minimize') || formatChordForDisplay('alt+mod+m')

  return (
    <div
      ref={winRef}
      role="dialog"
      aria-label={title}
      data-floating-pane={item.id}
      data-focused={focused ? 'true' : undefined}
      onPointerDownCapture={() => {
        paneStore.bringFloatingToFront(item.id)
        setFocused(true)
      }}
      onFocusCapture={() => setFocused(true)}
      onBlurCapture={(e) => {
        if (!e.currentTarget.contains(e.relatedTarget as Node | null)) {
          setFocused(false)
        }
      }}
      style={{
        left: activeRect.x,
        top: activeRect.y,
        width: activeRect.w,
        height: activeRect.h,
        zIndex: boundedZ,
      }}
      className="fixed flex max-h-[calc(100dvh-16px)] max-w-[calc(100vw-16px)] flex-col overflow-hidden rounded-[14px] border border-border/80 bg-card shadow-lg ring-1 ring-border/50 dark:border-foreground/20 dark:shadow-2xl dark:ring-white/[0.08]"
    >
      {/* Drag Title Bar */}
      <div
        onPointerDown={(e) => {
          if ((e.target as Element).closest('button')) return
          e.preventDefault()
          try {
            e.currentTarget.setPointerCapture(e.pointerId)
          } catch {
            /* ignore */
          }
          startRef.current = {
            px: e.clientX,
            py: e.clientY,
            x: activeRect.x,
            y: activeRect.y,
            w: activeRect.w,
            h: activeRect.h,
          }
          latestDraftRef.current = activeRect
          setDragging('move')
        }}
        onLostPointerCapture={() => {
          if (dragging === 'move') {
            const committed = latestDraftRef.current
            latestDraftRef.current = null
            setDragging(null)
            setDraftRect(null)
            if (committed) paneStore.updateFloatingPane(item.id, committed)
          }
        }}
        className="flex h-9 shrink-0 cursor-grab touch-none items-center justify-between gap-2 border-b border-border/60 bg-popover/95 px-2.5 select-none active:cursor-grabbing"
      >
        <div className="flex min-w-0 items-center gap-2">
          <ProgramIcon program={program} size="xs" />
          <span className="truncate text-xs font-medium text-foreground">{title}</span>
          <span className="hidden shrink-0 rounded-full bg-foreground/[0.06] px-1.5 py-0.5 font-mono text-[9.5px] text-muted-foreground sm:inline-block">
            悬浮窗
          </span>
        </div>
        <div className="flex shrink-0 items-center gap-0.5">
          {canToggleMode && (
            <button
              type="button"
              title={item.tab.kind === 'chat' ? '切换到终端视图' : '切换到对话视图'}
              aria-label={item.tab.kind === 'chat' ? '切换到终端视图' : '切换到对话视图'}
              onClick={() => toggleFloatingMode(item.tab.kind === 'chat' ? 'terminal' : 'chat')}
              className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground flex size-7 items-center justify-center rounded-full transition-colors sm:size-6"
            >
              {item.tab.kind === 'chat' ? (
                <Terminal className="size-3.5" />
              ) : (
                <MessageSquare className="size-3.5" />
              )}
            </button>
          )}
          <button
            type="button"
            title="停靠回分屏"
            aria-label="停靠回分屏"
            onClick={() => {
              paneStore.dockFloatingPane(item.id)
              window.dispatchEvent(new CustomEvent('kore:restore-terminal-focus'))
            }}
            className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground flex size-7 items-center justify-center rounded-full transition-colors sm:size-6"
          >
            <Dock className="size-3.5" />
          </button>
          <button
            type="button"
            title={`最小化为角落胶囊 (${minShortcut})`}
            aria-label="最小化为角落胶囊"
            onClick={() => {
              paneStore.toggleMinimizeFloatingPane(item.id)
              window.dispatchEvent(new CustomEvent('kore:restore-terminal-focus'))
            }}
            className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground flex size-7 items-center justify-center rounded-full transition-colors sm:size-6"
          >
            <Minimize2 className="size-3.5" />
          </button>
          <button
            type="button"
            title="关闭悬浮窗"
            aria-label="关闭悬浮窗"
            onClick={requestCloseFloating}
            className="text-muted-foreground hover:bg-[var(--bad-bg)] hover:text-[var(--bad)] flex size-7 items-center justify-center rounded-full transition-colors sm:size-6"
          >
            <X className="size-3.5" />
          </button>
        </div>
      </div>

      {/* Body */}
      <div className={cn('relative min-h-0 flex-1 overflow-hidden', bodyBgCls)}>
        {item.tab.kind === 'terminal' ? (
          <TerminalView
            nodeIp={item.tab.node_ip}
            name={item.tab.name}
            writable={effectiveWritable}
            winId={`flt-${item.id}`}
            window={item.tab.window}
            pane={item.tab.pane}
            cwd={liveSession?.live_cwd || liveSession?.cwd || item.tab.cwd}
            focused={focused}
            visible
            mobile={isMobile}
          />
        ) : item.tab.kind === 'chat' ? (
          <ChatView
            nodeIp={item.tab.node_ip}
            name={item.tab.name}
            writable={effectiveWritable}
            provider={effectiveProvider}
            runtime={effectiveRuntime}
            pane={liveSession?.pane_id || item.tab.pane}
            active={focused}
            visible
            onSwitchToTerminal={() => toggleFloatingMode('terminal')}
          />
        ) : item.tab.kind === 'browser' ? (
          <BrowserView
            winId={`flt-${item.id}`}
            url={item.tab.url}
            onUrlChange={(u) =>
              paneStore.updateFloatingPane(item.id, {
                tab: { ...item.tab, kind: 'browser', url: u },
              })
            }
          />
        ) : item.tab.kind === 'files' ? (
          <FilesView
            winId={`flt-${item.id}`}
            nodeIp={item.tab.node_ip}
            root={item.tab.root}
            path={item.tab.path}
            nodeName={item.tab.nodeName}
            selectedFile={item.tab.selectedFile}
          />
        ) : null}

        {dragging && <div className="absolute inset-0 z-20" aria-hidden />}
      </div>

      {/* Bottom-right resize grip */}
      <div
        role="separator"
        aria-label="调整悬浮窗大小"
        onPointerDown={(e) => {
          e.preventDefault()
          e.stopPropagation()
          try {
            e.currentTarget.setPointerCapture(e.pointerId)
          } catch {
            /* ignore */
          }
          startRef.current = {
            px: e.clientX,
            py: e.clientY,
            x: activeRect.x,
            y: activeRect.y,
            w: activeRect.w,
            h: activeRect.h,
          }
          latestDraftRef.current = activeRect
          setDragging('resize')
        }}
        onLostPointerCapture={() => {
          if (dragging === 'resize') {
            const committed = latestDraftRef.current
            latestDraftRef.current = null
            setDragging(null)
            setDraftRect(null)
            if (committed) paneStore.updateFloatingPane(item.id, committed)
          }
        }}
        className="absolute right-0 bottom-0 z-30 size-7 cursor-nwse-resize touch-none sm:size-5"
      >
        <span className="absolute right-1.5 bottom-1.5 size-2 border-r-2 border-b-2 border-muted-foreground/50" />
      </div>
    </div>
  )
}

function MinimizedCapsule({ item }: { item: FloatingPaneItem }) {
  const { roster } = useRosterCtx()
  const prefix = roster?.prefix || 'kore-'
  const labels = roster?.labels || emptyLabels
  const sessionTab =
    item.tab.kind === 'chat' || item.tab.kind === 'terminal' ? item.tab : null
  const liveSession = sessionTab
    ? roster?.sessions?.find(
        (s) => s.node_ip === sessionTab.node_ip && s.name === sessionTab.name,
      )
    : undefined
  const title = tabTitle(item.tab, labels, prefix)
  const program = sessionTab
    ? liveSession
      ? effectiveSessionProgram(liveSession)
      : sessionTab.provider || sessionTab.name
    : item.tab.kind
  const suppressClickRef = useRef(false)

  const onDragHandlePointerDown = (e: React.PointerEvent<HTMLButtonElement>) => {
    const startX = e.clientX
    const startY = e.clientY
    let moved = false
    try {
      e.currentTarget.setPointerCapture(e.pointerId)
    } catch {
      /* ignore */
    }
    const cleanup = () => {
      window.removeEventListener('pointermove', onMove)
      window.removeEventListener('pointerup', onUp)
      window.removeEventListener('pointercancel', onCancel)
      window.removeEventListener('blur', onCancel)
    }
    const onMove = (ev: PointerEvent) => {
      if (Math.hypot(ev.clientX - startX, ev.clientY - startY) > 10) {
        moved = true
      }
    }
    const onUp = (ev: PointerEvent) => {
      cleanup()
      if (moved) {
        suppressClickRef.current = true
        paneStore.updateFloatingPane(item.id, {
          corner: detectNearestCorner(ev.clientX, ev.clientY),
        })
      }
    }
    const onCancel = () => {
      cleanup()
    }
    window.addEventListener('pointermove', onMove)
    window.addEventListener('pointerup', onUp)
    window.addEventListener('pointercancel', onCancel)
    window.addEventListener('blur', onCancel)
  }

  return (
    <div className="pointer-events-auto flex h-9 max-w-[min(230px,calc(100vw-32px))] items-center gap-1 rounded-full border border-border/80 bg-popover/96 pr-1.5 pl-1 text-xs font-medium text-foreground shadow-lg backdrop-blur-md transition-transform hover:scale-[1.02] dark:border-white/[0.12] dark:shadow-[0_10px_28px_-8px_rgba(0,0,0,0.55)]">
      <button
        type="button"
        onPointerDown={onDragHandlePointerDown}
        onClick={() => {
          if (suppressClickRef.current) {
            suppressClickRef.current = false
            return
          }
          paneStore.toggleMinimizeFloatingPane(item.id)
        }}
        title="点击展开悬浮窗 · 拖拽可停靠至任意四角"
        className="flex min-w-0 flex-1 cursor-grab touch-none items-center gap-2 rounded-full py-1 pl-1.5 text-left active:cursor-grabbing focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
      >
        <ProgramIcon program={program} size="xs" />
        <span className="min-w-0 flex-1 truncate">{title}</span>
      </button>
      <button
        type="button"
        aria-label="展开悬浮窗"
        onClick={() => paneStore.toggleMinimizeFloatingPane(item.id)}
        className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground flex size-6 shrink-0 items-center justify-center rounded-full"
      >
        <Maximize2 className="size-3" />
      </button>
      <button
        type="button"
        aria-label="关闭悬浮窗"
        onClick={() => {
          window.dispatchEvent(
            new CustomEvent('kore:request-close-floating', { detail: { floatingId: item.id } }),
          )
        }}
        className="text-muted-foreground hover:bg-[var(--bad-bg)] hover:text-[var(--bad)] flex size-6 shrink-0 items-center justify-center rounded-full"
      >
        <X className="size-3" />
      </button>
    </div>
  )
}

export function FloatingPanesLayer() {
  const pane = usePaneState()
  const isMobile = useIsMobile()
  const [viewport, setViewport] = useState(() => ({
    vw: typeof window !== 'undefined' ? window.innerWidth : 1280,
    vh: typeof window !== 'undefined' ? window.innerHeight : 800,
  }))

  useEffect(() => {
    const onResize = () => {
      setViewport({ vw: window.innerWidth, vh: window.innerHeight })
    }
    window.addEventListener('resize', onResize)
    return () => window.removeEventListener('resize', onResize)
  }, [])

  // Map floating pane zIndex strictly into bounded 31..38 range (never colliding with z-40/z-45/z-50)
  const boundedZMap = useMemo(() => {
    const open = (pane.floatingPanes || [])
      .filter((p) => !p.minimized)
      .sort((a, b) => a.zIndex - b.zIndex)
    const map = new Map<string, number>()
    open.forEach((p, idx) => {
      map.set(p.id, 31 + Math.min(idx, 7))
    })
    return map
  }, [pane.floatingPanes])

  const floatingPanes = pane.floatingPanes || []

  if (floatingPanes.length === 0) return null

  const openPanes = floatingPanes.filter((p) => !p.minimized)
  const minimizedPanes = floatingPanes.filter((p) => p.minimized)

  const byCorner: Record<FloatingCorner, FloatingPaneItem[]> = {
    'top-left': [],
    'top-right': [],
    'bottom-left': [],
    'bottom-right': [],
  }
  for (const m of minimizedPanes) {
    byCorner[m.corner || 'bottom-right'].push(m)
  }

  return (
    <>
      {openPanes.map((item) => (
        <FloatingPaneWindow
          key={item.id}
          item={item}
          boundedZ={boundedZMap.get(item.id) ?? 31}
          viewport={viewport}
          isMobile={isMobile}
        />
      ))}

      {(['top-left', 'top-right', 'bottom-left', 'bottom-right'] as FloatingCorner[]).map(
        (corner) => {
          const items = byCorner[corner]
          if (items.length === 0) return null
          return (
            <div
              key={corner}
              className={cn(
                'pointer-events-none fixed z-[38] flex flex-col gap-2',
                cornerPositionClass(corner),
              )}
            >
              {items.map((item) => (
                <MinimizedCapsule key={item.id} item={item} />
              ))}
            </div>
          )
        },
      )}
    </>
  )
}
