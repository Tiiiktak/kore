import { useCallback, useEffect, useRef, useState } from 'react'
import { WmWindow } from './WmWindow'
import { WmSash } from './WmSash'
import {
  KORE_PANE_DRAG_MIME,
  KORE_SESSION_DRAG_MIME,
  computeDropZone,
  type PaneDropZone,
} from './PaneCard'
import {
  normalizeSessionWinState,
  useWmVersion,
  winTitle,
  wmStore,
  type SessionWinPayload,
} from '@/lib/wm/store'
import { WM_GAP, computeRects, listWins, type Rect, type Sash } from '@/lib/wm/tree'
import { useIsMobile } from '@/hooks/useIsMobile'
import { useKeyboardInset } from '@/hooks/useKeyboardInset'
import { cn } from '@/lib/utils'

const SWITCHER_H = 36

interface DragTarget {
  winId: string
  zone: PaneDropZone
  mode: 'move' | 'open'
}

// The multi-window stage. Desktop: paints Orca-style floating PaneCards over --app-canvas
// separated by 6px interactive sashes, with zoom maximize/restore and 5-zone drag-to-split
// for both pane rearrangement and dragging live sessions from the sidebar.
// Mobile: shows only the focused window full-bleed with a bottom switcher.
export function WmStage() {
  useWmVersion()
  const mobile = useIsMobile()
  const kbInset = useKeyboardInset()
  const ref = useRef<HTMLDivElement>(null)
  const [box, setBox] = useState({ w: 0, h: 0 })
  const [draggingPaneId, setDraggingPaneId] = useState<string | null>(null)
  const [koreDragActive, setKoreDragActive] = useState(false)
  const [dragTarget, setDragTarget] = useState<DragTarget | null>(null)

  useEffect(() => {
    const el = ref.current
    if (!el) return
    const ro = new ResizeObserver(() => {
      const r = el.getBoundingClientRect()
      setBox({ w: r.width, h: r.height })
    })
    ro.observe(el)
    return () => ro.disconnect()
  }, [])

  // Always clear drag overlays on dragend / drop anywhere in the window (including Esc cancel).
  useEffect(() => {
    const clear = () => {
      setDraggingPaneId(null)
      setKoreDragActive(false)
      setDragTarget(null)
    }
    window.addEventListener('dragend', clear)
    window.addEventListener('drop', clear)
    return () => {
      window.removeEventListener('dragend', clear)
      window.removeEventListener('drop', clear)
    }
  }, [])

  const onPaneDragStart = useCallback((winId: string) => {
    setDraggingPaneId(winId)
    setKoreDragActive(true)
  }, [])

  const onPaneDragEnd = useCallback(() => {
    setDraggingPaneId(null)
    setKoreDragActive(false)
    setDragTarget(null)
  }, [])

  const onPaneDragOver = useCallback(
    (winId: string, e: React.DragEvent<HTMLDivElement>) => {
      const types = Array.from(e.dataTransfer.types || [])
      const isPane = draggingPaneId !== null || types.includes(KORE_PANE_DRAG_MIME)
      const isSession = !isPane && types.includes(KORE_SESSION_DRAG_MIME)
      if (!isPane && !isSession) return

      if (isPane && draggingPaneId === winId) {
        setDragTarget((prev) => (prev ? null : prev))
        return
      }

      e.preventDefault()
      e.dataTransfer.dropEffect = isPane ? 'move' : 'copy'
      setKoreDragActive(true)

      const zone = computeDropZone(e.currentTarget.getBoundingClientRect(), e.clientX, e.clientY)
      const mode: 'move' | 'open' = isPane ? 'move' : 'open'
      setDragTarget((prev) =>
        prev && prev.winId === winId && prev.zone === zone && prev.mode === mode
          ? prev
          : { winId, zone, mode },
      )
    },
    [draggingPaneId],
  )

  const onPaneDrop = useCallback(
    (winId: string, e: React.DragEvent<HTMLDivElement>) => {
      const types = Array.from(e.dataTransfer.types || [])
      const hasPane = draggingPaneId !== null || types.includes(KORE_PANE_DRAG_MIME)
      const hasSession = !hasPane && types.includes(KORE_SESSION_DRAG_MIME)
      if (!hasPane && !hasSession) return

      e.preventDefault()
      const zone = computeDropZone(e.currentTarget.getBoundingClientRect(), e.clientX, e.clientY)
      const sourceWinId = e.dataTransfer.getData(KORE_PANE_DRAG_MIME) || draggingPaneId
      const rawSession = hasSession ? e.dataTransfer.getData(KORE_SESSION_DRAG_MIME) : ''

      setDraggingPaneId(null)
      setKoreDragActive(false)
      setDragTarget(null)

      if (hasPane && sourceWinId && sourceWinId !== winId) {
        wmStore.moveWin(sourceWinId, winId, zone)
        return
      }

      if (hasSession && rawSession) {
        try {
          const payload = JSON.parse(rawSession) as SessionWinPayload
          if (!payload || !payload.node_ip || !payload.name) return
          if (zone === 'center') {
            wmStore.setWin(winId, 'term', normalizeSessionWinState(payload))
          } else {
            const dir: 'row' | 'col' = zone === 'left' || zone === 'right' ? 'row' : 'col'
            const place: 'before' | 'after' = zone === 'left' || zone === 'top' ? 'before' : 'after'
            wmStore.splitWinWith(winId, dir, place, payload)
          }
        } catch {
          /* ignore malformed drag payload */
        }
      }
    },
    [draggingPaneId],
  )

  const ws = wmStore.active()
  const ready = ws && box.w > 0 && box.h > 0

  if (mobile) {
    const ids = ws ? listWins(ws.root) : []
    const fid = ws && ws.focused && ids.includes(ws.focused) ? ws.focused : ids[0]
    const multi = ids.length > 1
    return (
      <div className="bg-[var(--app-canvas)] absolute inset-0 flex flex-col" style={{ bottom: kbInset }}>
        <div ref={ref} className="relative min-h-0 flex-1">
          {ready && fid && (
            <WmWindow
              key={fid}
              rect={{ win: fid, x: 0, y: 0, w: box.w, h: box.h }}
              active
              mobile
              singlePane
            />
          )}
        </div>
        {multi && (
          <div
            className="bg-background flex shrink-0 items-center gap-1 overflow-x-auto border-t px-2 py-1 [scrollbar-width:none]"
            style={{ height: SWITCHER_H }}
          >
            {ids.map((id) => {
              const w = wmStore.get().wins[id]
              return (
                <button
                  key={id}
                  onClick={() => wmStore.focus(id)}
                  className={cn(
                    'flex h-7 shrink-0 items-center rounded-md px-2.5 text-xs',
                    id === fid ? 'bg-card text-foreground shadow-sm' : 'text-muted-foreground',
                  )}
                >
                  {w ? winTitle(w) : '窗口'}
                </button>
              )
            })}
          </div>
        )}
      </div>
    )
  }

  const rects: Rect[] = []
  const sashes: Sash[] = []
  if (ready) computeRects(ws.root, 0, 0, box.w, box.h, rects, sashes, WM_GAP)

  const singlePane = rects.length <= 1
  const zoomedId = ws ? wmStore.zoomedWinId(ws) : null

  return (
    <div
      className="bg-[var(--app-canvas)] absolute inset-0 p-1.5"
      onDragEnter={(e) => {
        const types = Array.from(e.dataTransfer.types || [])
        if (types.includes(KORE_PANE_DRAG_MIME) || types.includes(KORE_SESSION_DRAG_MIME)) {
          setKoreDragActive(true)
        }
      }}
      onDragLeave={(e) => {
        if (!e.currentTarget.contains(e.relatedTarget as Node | null)) {
          setDragTarget(null)
          if (!draggingPaneId) setKoreDragActive(false)
        }
      }}
    >
      <div ref={ref} className="relative size-full">
        {rects.map((r) => {
          const isZoomed = zoomedId === r.win
          const isHidden = zoomedId !== null && !isZoomed
          const effectiveRect: Rect = isZoomed
            ? { win: r.win, x: 0, y: 0, w: box.w, h: box.h }
            : r
          return (
            <WmWindow
              key={r.win}
              rect={effectiveRect}
              active={ws?.focused === r.win}
              singlePane={singlePane}
              zoomed={isZoomed}
              hidden={isHidden}
              isDragSource={draggingPaneId === r.win}
              dragActive={koreDragActive}
              dropZone={dragTarget?.winId === r.win ? dragTarget.zone : null}
              dropMode={dragTarget?.winId === r.win ? dragTarget.mode : 'move'}
              onPaneDragStart={onPaneDragStart}
              onPaneDragEnd={onPaneDragEnd}
              onPaneDragOver={onPaneDragOver}
              onPaneDrop={onPaneDrop}
            />
          )
        })}
        {!zoomedId &&
          sashes.map((s) => (
            <WmSash key={s.id} sash={s} box={box} />
          ))}
      </div>
    </div>
  )
}
