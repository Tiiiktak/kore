// REX-46: Floating Panes Overlay (⌥⌘Enter) with smooth pointer drag/resize +
// Minimize to 4-corner draggable capsules (⌥⌘M).

import { useEffect, useRef, useState } from 'react'
import {
  Dock,
  Maximize2,
  Minimize2,
  X,
} from 'lucide-react'
import { ChatView } from '@/components/chat/ChatView'
import { BrowserView } from '@/components/wm/BrowserView'
import { FilesView } from '@/components/wm/FilesView'
import { emptyLabels } from '@/lib/kore'
import { paneStore, tabTitle, usePaneState } from '@/lib/pane/store'
import type { FloatingCorner, FloatingPaneItem } from '@/lib/pane/types'
import { RexTerminalView } from '@/lib/rex-term-bridge'
import { useRosterCtx } from '@/lib/roster-context'
import { cn } from '@/lib/utils'
import { ProgramIcon } from './ProgramIcon'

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

function FloatingPaneWindow({ item }: { item: FloatingPaneItem }) {
  const { roster } = useRosterCtx()
  const prefix = roster?.prefix || 'kore-'
  const labels = roster?.labels || emptyLabels
  const [dragging, setDragging] = useState<'move' | 'resize' | null>(null)
  const [focused, setFocused] = useState(false)
  const winRef = useRef<HTMLDivElement>(null)
  const startRef = useRef({ px: 0, py: 0, x: 0, y: 0, w: 0, h: 0 })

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
      if (dragging === 'move') {
        const vw = window.innerWidth
        const vh = window.innerHeight
        const nx = Math.max(8, Math.min(vw - 120, Math.round(startRef.current.x + dx)))
        const ny = Math.max(8, Math.min(vh - 64, Math.round(startRef.current.y + dy)))
        paneStore.updateFloatingPane(item.id, { x: nx, y: ny })
      } else {
        const nw = Math.max(320, Math.min(window.innerWidth - 24, Math.round(startRef.current.w + dx)))
        const nh = Math.max(220, Math.min(window.innerHeight - 24, Math.round(startRef.current.h + dy)))
        paneStore.updateFloatingPane(item.id, { w: nw, h: nh })
      }
    }
    const onUp = () => setDragging(null)
    window.addEventListener('pointermove', onMove)
    window.addEventListener('pointerup', onUp)
    window.addEventListener('pointercancel', onUp)
    return () => {
      window.removeEventListener('pointermove', onMove)
      window.removeEventListener('pointerup', onUp)
      window.removeEventListener('pointercancel', onUp)
    }
  }, [dragging, item.id])

  const title = tabTitle(item.tab, labels, prefix)
  const program =
    item.tab.kind === 'chat' || item.tab.kind === 'terminal'
      ? item.tab.provider || item.tab.name
      : item.tab.kind

  return (
    <div
      ref={winRef}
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
        left: item.x,
        top: item.y,
        width: item.w,
        height: item.h,
        zIndex: item.zIndex,
      }}
      className="fixed flex flex-col overflow-hidden rounded-[14px] border border-foreground/20 bg-card shadow-[0_22px_60px_-14px_rgba(0,0,0,0.65)] ring-1 ring-white/[0.08]"
    >
      {/* Drag Title Bar */}
      <div
        onPointerDown={(e) => {
          if ((e.target as Element).closest('button')) return
          e.preventDefault()
          paneStore.bringFloatingToFront(item.id)
          startRef.current = {
            px: e.clientX,
            py: e.clientY,
            x: item.x,
            y: item.y,
            w: item.w,
            h: item.h,
          }
          setDragging('move')
        }}
        className="flex h-9 shrink-0 cursor-grab items-center justify-between gap-2 border-b border-border/60 bg-popover/95 px-2.5 select-none active:cursor-grabbing"
      >
        <div className="flex min-w-0 items-center gap-2">
          <ProgramIcon program={program} size="xs" />
          <span className="truncate text-xs font-medium text-foreground">{title}</span>
          <span className="rounded-full bg-foreground/[0.06] px-1.5 py-0.5 font-mono text-[9.5px] text-muted-foreground">
            悬浮窗
          </span>
        </div>
        <div className="flex shrink-0 items-center gap-0.5">
          <button
            type="button"
            title="停靠回分屏"
            aria-label="停靠回分屏"
            onClick={() => paneStore.dockFloatingPane(item.id)}
            className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground flex size-6 items-center justify-center rounded-full transition-colors"
          >
            <Dock className="size-3.5" />
          </button>
          <button
            type="button"
            title="最小化为角落胶囊 (⌥⌘M)"
            aria-label="最小化为角落胶囊"
            onClick={() => paneStore.toggleMinimizeFloatingPane(item.id)}
            className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground flex size-6 items-center justify-center rounded-full transition-colors"
          >
            <Minimize2 className="size-3.5" />
          </button>
          <button
            type="button"
            title="关闭悬浮窗"
            aria-label="关闭悬浮窗"
            onClick={() => paneStore.closeFloatingPane(item.id)}
            className="text-muted-foreground hover:bg-[var(--bad-bg)] hover:text-[var(--bad)] flex size-6 items-center justify-center rounded-full transition-colors"
          >
            <X className="size-3.5" />
          </button>
        </div>
      </div>

      {/* Body */}
      <div className="relative min-h-0 flex-1 overflow-hidden bg-[var(--term-bg)]">
        {item.tab.kind === 'terminal' ? (
          <RexTerminalView
            nodeIp={item.tab.node_ip}
            name={item.tab.name}
            writable={item.tab.writable}
            winId={`flt-${item.id}`}
            window={item.tab.window}
            pane={item.tab.pane}
            cwd={item.tab.cwd}
            focused={focused}
            visible
          />
        ) : item.tab.kind === 'chat' ? (
          <ChatView
            nodeIp={item.tab.node_ip}
            name={item.tab.name}
            writable={item.tab.writable}
            provider={item.tab.provider}
            runtime={item.tab.runtime}
            pane={item.tab.pane}
            active={focused}
            visible
            onSwitchToTerminal={() => {
              const chatTab = item.tab
              if (chatTab.kind !== 'chat') return
              paneStore.updateFloatingPane(item.id, {
                tab: {
                  id: chatTab.id,
                  kind: 'terminal',
                  node_ip: chatTab.node_ip,
                  name: chatTab.name,
                  writable: chatTab.writable,
                  label: chatTab.label,
                  node: chatTab.node,
                  provider: chatTab.provider,
                  runtime: chatTab.runtime,
                  cwd: chatTab.cwd,
                },
              })
            }}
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
          startRef.current = {
            px: e.clientX,
            py: e.clientY,
            x: item.x,
            y: item.y,
            w: item.w,
            h: item.h,
          }
          setDragging('resize')
        }}
        className="absolute right-0 bottom-0 z-30 size-4 cursor-nwse-resize"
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
  const title = tabTitle(item.tab, labels, prefix)
  const program =
    item.tab.kind === 'chat' || item.tab.kind === 'terminal'
      ? item.tab.provider || item.tab.name
      : item.tab.kind

  const onPointerDown = (e: React.PointerEvent) => {
    if ((e.target as Element).closest('button')) return
    const startX = e.clientX
    const startY = e.clientY
    let moved = false
    const onMove = (ev: PointerEvent) => {
      if (Math.hypot(ev.clientX - startX, ev.clientY - startY) > 10) {
        moved = true
      }
    }
    const onUp = (ev: PointerEvent) => {
      window.removeEventListener('pointermove', onMove)
      window.removeEventListener('pointerup', onUp)
      if (moved) {
        paneStore.updateFloatingPane(item.id, {
          corner: detectNearestCorner(ev.clientX, ev.clientY),
        })
      } else {
        paneStore.toggleMinimizeFloatingPane(item.id)
      }
    }
    window.addEventListener('pointermove', onMove)
    window.addEventListener('pointerup', onUp)
  }

  return (
    <div
      role="button"
      tabIndex={0}
      onPointerDown={onPointerDown}
      onKeyDown={(e) => {
        if (e.key === 'Enter' || e.key === ' ') {
          e.preventDefault()
          paneStore.toggleMinimizeFloatingPane(item.id)
        }
      }}
      title="点击展开悬浮窗 · 拖拽可停靠至任意四角"
      className="pointer-events-auto flex h-9 max-w-[230px] cursor-grab items-center gap-2 rounded-full border border-border/80 bg-popover/96 pr-1.5 pl-2.5 text-xs font-medium text-foreground shadow-[0_10px_28px_-8px_rgba(0,0,0,0.55)] backdrop-blur-md transition-transform hover:scale-[1.02] active:cursor-grabbing dark:border-white/[0.12]"
    >
      <ProgramIcon program={program} size="xs" />
      <span className="min-w-0 flex-1 truncate">{title}</span>
      <button
        type="button"
        aria-label="展开悬浮窗"
        onClick={(e) => {
          e.stopPropagation()
          paneStore.toggleMinimizeFloatingPane(item.id)
        }}
        className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground flex size-6 shrink-0 items-center justify-center rounded-full"
      >
        <Maximize2 className="size-3" />
      </button>
      <button
        type="button"
        aria-label="关闭悬浮窗"
        onClick={(e) => {
          e.stopPropagation()
          paneStore.closeFloatingPane(item.id)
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
  if (!pane.floatingPanes || pane.floatingPanes.length === 0) return null

  const openPanes = pane.floatingPanes.filter((p) => !p.minimized)
  const minimizedPanes = pane.floatingPanes.filter((p) => p.minimized)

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
        <FloatingPaneWindow key={item.id} item={item} />
      ))}

      {(['top-left', 'top-right', 'bottom-left', 'bottom-right'] as FloatingCorner[]).map(
        (corner) => {
          const items = byCorner[corner]
          if (items.length === 0) return null
          return (
            <div
              key={corner}
              className={cn(
                'pointer-events-none fixed z-40 flex flex-col gap-2',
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
