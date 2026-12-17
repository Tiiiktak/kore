import { useCallback, useEffect, useRef, useState } from 'react'
import { useIsMobile } from '@/hooks/useIsMobile'
import { useVisualViewport } from '@/hooks/useVisualViewport'
import {
  effectiveSessionProvider,
  emptyLabels,
  sessionSupportsChatToggle,
} from '@/lib/kore'
import {
  KORE_SESSION_MIME,
  KORE_TAB_MIME,
  computeDropZone,
  isKoreDragEvent,
  type SessionDragPayload,
  type TabDragPayload,
} from '@/lib/pane/dnd'
import { paneStore, tabTitle, usePaneState } from '@/lib/pane/store'
import {
  PANE_COL_GAP,
  PANE_COMPACT_GAP,
  PANE_GAP,
  PANE_MIN_H,
  PANE_MIN_W,
  PANE_TABLET_MIN_W,
  computeGroupRects,
  findSplitNode,
  listGroupIds,
  regionOfSplit,
  type GroupRect,
  type GroupSash,
} from '@/lib/pane/tree'
import type { DropZone } from '@/lib/pane/types'
import { useRosterCtx } from '@/lib/roster-context'
import { isTerminalOnlyProvider } from '@/lib/runtime/client-runtime'
import { getLastSessionView, getSessionPref, sessionPrefKey } from '@/lib/session-prefs'
import { cn } from '@/lib/utils'
import { TabGroupPanel } from './TabGroupPanel'

function PaneSash({
  sash,
  box,
  paneGap,
  colGap,
}: {
  sash: GroupSash
  box: { w: number; h: number }
  paneGap: number
  colGap: number
}) {
  const ref = useRef<HTMLDivElement>(null)
  const horiz = sash.dir === 'row'
  const g = horiz ? paneGap : colGap
  const minW = box.w < 640 ? PANE_TABLET_MIN_W : PANE_MIN_W

  const onPointerDown = (e: React.PointerEvent) => {
    if (e.button !== 0) return
    e.preventDefault()
    const el = ref.current
    if (!el || !el.parentElement) return
    el.setPointerCapture(e.pointerId)
    el.dataset.on = '1'

    let raf = 0
    let lastX = 0
    let lastY = 0

    const apply = () => {
      raf = 0
      const st = paneStore.get()
      const reg = regionOfSplit(st.root, box, sash.id, paneGap, colGap)
      if (!reg) return
      const span = horiz ? reg.w : reg.h
      if (span <= g) return
      const start = horiz ? reg.x : reg.y
      const pos = horiz ? lastX : lastY
      const minPx = Math.min(horiz ? minW : PANE_MIN_H, Math.max(80, (span - g) / 2))
      let r = (pos - start) / span
      r = Math.max(minPx / span, Math.min(1 - minPx / span, r))
      if (Number.isFinite(r)) paneStore.setSplitRatio(sash.id, r, { manual: true })
    }

    const stageRect = el.parentElement.getBoundingClientRect()
    const move = (ev: PointerEvent) => {
      lastX = ev.clientX - stageRect.left
      lastY = ev.clientY - stageRect.top
      if (!raf) raf = requestAnimationFrame(apply)
    }
    const up = () => {
      if (raf) cancelAnimationFrame(raf)
      delete el.dataset.on
      paneStore.flushPersist()
      el.removeEventListener('pointermove', move)
      el.removeEventListener('pointerup', up)
      el.removeEventListener('pointercancel', up)
      el.removeEventListener('lostpointercapture', up)
    }
    el.addEventListener('pointermove', move)
    el.addEventListener('pointerup', up)
    el.addEventListener('pointercancel', up)
    el.addEventListener('lostpointercapture', up)
  }

  const onKeyDown = (e: React.KeyboardEvent) => {
    const split = findSplitNode(paneStore.get().root, sash.id)
    if (!split) return
    if (e.key === 'Enter' || e.key === '0') {
      e.preventDefault()
      paneStore.setSplitRatio(sash.id, 0.5, { manual: false, persistNow: true })
      return
    }
    const step = e.shiftKey ? 0.1 : 0.04
    if (horiz && (e.key === 'ArrowLeft' || e.key === 'ArrowRight')) {
      e.preventDefault()
      const delta = e.key === 'ArrowRight' ? step : -step
      paneStore.setSplitRatio(sash.id, split.ratio + delta, { manual: true, persistNow: true })
    } else if (!horiz && (e.key === 'ArrowUp' || e.key === 'ArrowDown')) {
      e.preventDefault()
      const delta = e.key === 'ArrowDown' ? step : -step
      paneStore.setSplitRatio(sash.id, split.ratio + delta, { manual: true, persistNow: true })
    }
  }

  const currentSplit = findSplitNode(paneStore.get().root, sash.id)
  const pct = currentSplit ? Math.round(currentSplit.ratio * 100) : 50

  return (
    <div
      ref={ref}
      tabIndex={0}
      onPointerDown={onPointerDown}
      onKeyDown={onKeyDown}
      onDoubleClick={() => paneStore.setSplitRatio(sash.id, 0.5, { manual: false, persistNow: true })}
      title="拖拽调整分屏比例 · 双击均分"
      aria-label="调整分屏比例"
      aria-valuemin={10}
      aria-valuemax={90}
      aria-valuenow={pct}
      className={cn(
        'pane-divider absolute touch-none select-none',
        horiz ? 'is-vertical' : 'is-horizontal',
      )}
      style={{ left: sash.x, top: sash.y, width: sash.w, height: sash.h }}
      role="separator"
      aria-orientation={horiz ? 'vertical' : 'horizontal'}
    >
      <span className="pane-divider__pill" aria-hidden="true" />
    </div>
  )
}

export function TabGroupStage({
  onOpenMobileMenu,
  mobileHasAlert = null,
  chromeVisible,
}: {
  onOpenMobileMenu?: () => void
  mobileHasAlert?: 'waiting' | 'done' | null
  chromeVisible?: boolean
} = {}) {
  const state = usePaneState()
  const effectiveChromeVisible =
    chromeVisible ?? (state.chromeVisibility === 'always' && state.leftOpen)
  const { roster } = useRosterCtx()
  const mobile = useIsMobile()
  const { keyboardOpen: mobileKbOpen } = useVisualViewport()
  const mobileChatDefaultedRef = useRef<Set<string>>(new Set())

  const stageRef = useRef<HTMLDivElement>(null)
  const [box, setBox] = useState({ w: 0, h: 0 })
  const [draggingTab, setDraggingTab] = useState<TabDragPayload | null>(null)
  const [koreDragActive, setKoreDragActive] = useState(false)
  const [dragTarget, setDragTarget] = useState<{ groupId: string; zone: DropZone } | null>(null)

  useEffect(() => {
    const el = stageRef.current
    if (!el) return
    const update = () => {
      const r = el.getBoundingClientRect()
      setBox((prev) => (prev.w === r.width && prev.h === r.height ? prev : { w: r.width, h: r.height }))
    }
    update()
    const ro = new ResizeObserver(update)
    ro.observe(el)
    return () => ro.disconnect()
  }, [mobile])

  // Always clear drag overlays on dragend / drop anywhere (including Esc cancel).
  useEffect(() => {
    const clear = () => {
      setDraggingTab(null)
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

  const onTabDragStart = useCallback((payload: TabDragPayload) => {
    setDraggingTab(payload)
    setKoreDragActive(true)
  }, [])

  const onTabDragEnd = useCallback(() => {
    setDraggingTab(null)
    setKoreDragActive(false)
    setDragTarget(null)
  }, [])

  const onGroupDragOver = useCallback(
    (groupId: string, e: React.DragEvent<HTMLDivElement>) => {
      const hasTab = draggingTab !== null || Array.from(e.dataTransfer.types || []).includes(KORE_TAB_MIME)
      const hasSession = !hasTab && Array.from(e.dataTransfer.types || []).includes(KORE_SESSION_MIME)
      if (!hasTab && !hasSession) return

      const zone = computeDropZone(e.clientX, e.clientY, e.currentTarget.getBoundingClientRect())

      if (hasTab && draggingTab && draggingTab.fromGroupId === groupId) {
        const g = paneStore.get().groups[groupId]
        if (!g || g.tabIds.length <= 1 || zone === 'center') {
          setDragTarget((prev) => (prev ? null : prev))
          return
        }
      }

      e.preventDefault()
      e.dataTransfer.dropEffect = hasTab ? 'move' : 'copy'
      setKoreDragActive(true)
      setDragTarget((prev) =>
        prev && prev.groupId === groupId && prev.zone === zone ? prev : { groupId, zone },
      )
    },
    [draggingTab],
  )

  const onGroupDrop = useCallback(
    (groupId: string, e: React.DragEvent<HTMLDivElement>) => {
      const types = Array.from(e.dataTransfer.types || [])
      const hasTab = draggingTab !== null || types.includes(KORE_TAB_MIME)
      const hasSession = !hasTab && types.includes(KORE_SESSION_MIME)
      if (!hasTab && !hasSession) return

      e.preventDefault()
      const zone = computeDropZone(e.clientX, e.clientY, e.currentTarget.getBoundingClientRect())
      const rawTab = types.includes(KORE_TAB_MIME) ? e.dataTransfer.getData(KORE_TAB_MIME) : ''
      const rawSession = hasSession ? e.dataTransfer.getData(KORE_SESSION_MIME) : ''

      const fallbackTab = draggingTab
      setDraggingTab(null)
      setKoreDragActive(false)
      setDragTarget(null)

      if (hasTab) {
        let payload: TabDragPayload | null = null
        if (rawTab) {
          try {
            payload = JSON.parse(rawTab) as TabDragPayload
          } catch {
            payload = null
          }
        }
        if (!payload) payload = fallbackTab
        if (payload?.tabId && payload?.fromGroupId) {
          paneStore.moveTab(payload.tabId, payload.fromGroupId, groupId, zone)
        }
        return
      }

      if (hasSession && rawSession) {
        try {
          const payload = JSON.parse(rawSession) as SessionDragPayload
          if (!payload?.node_ip || !payload?.name) return
          const liveSess = roster?.sessions?.find(
            (s) => s.node_ip === payload.node_ip && s.name === payload.name,
          )
          const effProvider = liveSess ? effectiveSessionProvider(liveSess) : payload.provider
          const chatCapable = sessionSupportsChatToggle(liveSess, effProvider)
          const prefKey = sessionPrefKey(payload.node_ip, payload.name)
          const isStructured = (liveSess?.runtime || payload.runtime) === 'structured'
          const canChat = !isStructured && (!isTerminalOnlyProvider(effProvider) || chatCapable)
          const kind: 'chat' | 'terminal' = isStructured
            ? 'chat'
            : !canChat
              ? 'terminal'
              : (getSessionPref(prefKey).view ??
                  (mobile ? 'chat' : getLastSessionView()) ??
                  payload.preferredKind ??
                  'terminal')

          if (zone === 'center') {
            paneStore.openSession(
              {
                node_ip: payload.node_ip,
                name: payload.name,
                writable: payload.writable,
                label: payload.label,
                node: payload.node,
                provider: effProvider,
                runtime: liveSess?.runtime || payload.runtime,
                chatCapable,
                defaultKind: payload.preferredKind,
              },
              { groupId },
            )
          } else {
            const split = zone === 'top' ? 'up' : zone === 'bottom' ? 'down' : zone
            const spec =
              kind === 'chat'
                ? ({
                    kind: 'chat',
                    node_ip: payload.node_ip,
                    name: payload.name,
                    writable: payload.writable,
                    label: payload.label,
                    node: payload.node,
                    provider: effProvider,
                    runtime: liveSess?.runtime || payload.runtime,
                    chatCapable,
                  } as const)
                : ({
                    kind: 'terminal',
                    node_ip: payload.node_ip,
                    name: payload.name,
                    writable: payload.writable,
                    label: payload.label,
                    node: payload.node,
                    provider: effProvider,
                    runtime: liveSess?.runtime || payload.runtime,
                    chatCapable,
                  } as const)
            paneStore.openTab(spec, { groupId, split, dedupe: false })
          }
        } catch {
          /* ignore malformed session drag payload */
        }
      }
    },
    [draggingTab, mobile, roster],
  )

  const groupIds = listGroupIds(state.root)
  const groupCount = groupIds.length
  const zoomedId = paneStore.zoomedGroupId()
  const activeMobileGid = state.groups[state.focusedGroupId] ? state.focusedGroupId : groupIds[0]
  const activeMobileGroup = activeMobileGid ? state.groups[activeMobileGid] : null
  const activeMobileTab = activeMobileGroup?.activeTabId
    ? state.tabs[activeMobileGroup.activeTabId] ?? null
    : null

  // Chat-First Mobile Default: on narrow mobile screens, default chat-capable / bound Agent
  // sessions to Chat view (with 1-tap [对话 | 终端] Terminal Peek in the header), while keeping
  // pure shell sessions and user-pinned terminal sessions in Terminal view.
  useEffect(() => {
    if (!mobile || !activeMobileTab || activeMobileTab.kind !== 'terminal') return
    const prefKey = sessionPrefKey(activeMobileTab.node_ip, activeMobileTab.name)
    if (getSessionPref(prefKey).view || mobileChatDefaultedRef.current.has(prefKey)) return
    const liveSession = roster?.sessions?.find(
      (s) => s.node_ip === activeMobileTab.node_ip && s.name === activeMobileTab.name,
    )
    if (!liveSession) return
    if (!sessionSupportsChatToggle(liveSession, activeMobileTab.provider)) return
    const isBoundOrChatReady = Boolean(
      liveSession.chat_capable ||
        liveSession.bound_session_id ||
        liveSession.has_transcript ||
        liveSession.runtime === 'structured' ||
        (liveSession.detected_provider && liveSession.detected_provider !== 'shell'),
    )
    if (!isBoundOrChatReady) return
    mobileChatDefaultedRef.current.add(prefKey)
    paneStore.setTabMode(activeMobileTab.id, 'chat')
  }, [mobile, activeMobileTab, roster])

  if (mobile) {
    const activeGid = activeMobileGid
    const activeGroup = activeMobileGroup
    const prefix = roster?.prefix || 'kore-'
    const labels = roster?.labels || emptyLabels

    return (
      <div className="bg-[var(--app-canvas)] absolute inset-0 flex flex-col overflow-hidden">
        <div ref={stageRef} className="relative min-h-0 flex-1 overflow-hidden">
          {activeGroup && box.w > 0 && box.h > 0 && (
            <TabGroupPanel
              key={activeGroup.id}
              group={activeGroup}
              tabs={state.tabs}
              rect={{ groupId: activeGroup.id, x: 0, y: 0, w: box.w, h: box.h }}
              isFocused
              groupCount={1}
              zoomed={false}
              hidden={false}
              mobile
              onOpenMobileMenu={onOpenMobileMenu}
              mobileHasAlert={mobileHasAlert}
            />
          )}
        </div>
        {groupCount > 1 && (
          <div
            className="kore-mobile-glass border-border/70 flex min-h-[44px] shrink-0 items-center gap-1.5 overflow-x-auto border-t px-2 pt-1 [scrollbar-width:none] [&::-webkit-scrollbar]:hidden dark:border-white/[0.08]"
            style={{
              paddingBottom: mobileKbOpen ? '4px' : 'max(6px, env(safe-area-inset-bottom, 0px))',
            }}
          >
            {groupIds.map((gid, i) => {
              const g = state.groups[gid]
              if (!g) return null
              const activeTab = g.activeTabId ? state.tabs[g.activeTabId] : null
              const label = activeTab ? tabTitle(activeTab, labels, prefix) : `面板 ${i + 1}`
              return (
                <button
                  key={gid}
                  type="button"
                  onClick={() => paneStore.focusGroup(gid)}
                  className={cn(
                    'flex h-9 shrink-0 items-center rounded-lg px-3 text-xs transition-colors',
                    gid === activeGid
                      ? 'bg-accent text-foreground font-medium'
                      : 'text-muted-foreground hover:text-foreground',
                  )}
                >
                  {label}
                </button>
              )
            })}
          </div>
        )}
      </div>
    )
  }

  const isCompact = state.density === 'compact'
  const paneGap = isCompact ? PANE_COMPACT_GAP : PANE_GAP
  const colGap = isCompact ? PANE_COMPACT_GAP : PANE_COL_GAP
  const ready = box.w > 0 && box.h > 0
  const { rects, sashes } = ready
    ? computeGroupRects(state.root, 0, 0, box.w, box.h, paneGap, colGap)
    : { rects: [] as GroupRect[], sashes: [] as GroupSash[] }

  let topLeftGroupId: string | null = zoomedId
  if (!topLeftGroupId) {
    let best: GroupRect | null = null
    for (const r of rects) {
      if (!state.groups[r.groupId]) continue
      if (!best || r.y < best.y || (r.y === best.y && r.x < best.x)) {
        best = r
      }
    }
    topLeftGroupId = best?.groupId ?? null
  }

  return (
    <div
      className={cn(
        'bg-[var(--app-canvas)] absolute inset-0 overflow-hidden',
        isCompact ? 'p-1' : 'p-2',
        state.paneHeaderVisibility === 'always' && (!effectiveChromeVisible || state.dockPosition !== 'top') && 'pt-0',
        effectiveChromeVisible && state.dockPosition === 'left' && 'pl-0',
        effectiveChromeVisible && state.dockPosition === 'right' && 'pr-0',
        effectiveChromeVisible && state.dockPosition === 'bottom' && 'pb-0',
        effectiveChromeVisible && state.dockPosition === 'top' && state.paneHeaderVisibility !== 'hidden' && 'pt-0',
      )}
      onDragEnter={(e) => {
        if (isKoreDragEvent(e.dataTransfer)) {
          setKoreDragActive(true)
        }
      }}
      onDragLeave={(e) => {
        if (!e.currentTarget.contains(e.relatedTarget as Node | null)) {
          setDragTarget(null)
          if (!draggingTab) setKoreDragActive(false)
        }
      }}
    >
      <div ref={stageRef} className="relative size-full">
        {rects.map((r) => {
          const group = state.groups[r.groupId]
          if (!group) return null
          const isZoomed = zoomedId === r.groupId
          const isHidden = zoomedId !== null && !isZoomed
          const effectiveRect: GroupRect = isZoomed
            ? { groupId: r.groupId, x: 0, y: 0, w: box.w, h: box.h }
            : r

          return (
            <TabGroupPanel
              key={r.groupId}
              group={group}
              tabs={state.tabs}
              rect={effectiveRect}
              isFocused={state.focusedGroupId === r.groupId}
              groupCount={groupCount}
              zoomed={isZoomed}
              hidden={isHidden}
              reserveLeftSpacer={!mobile && !effectiveChromeVisible && r.groupId === topLeftGroupId}
              dragActive={koreDragActive}
              dropZone={dragTarget?.groupId === r.groupId ? dragTarget.zone : null}
              onGroupDragOver={onGroupDragOver}
              onGroupDrop={onGroupDrop}
              onTabDragStart={onTabDragStart}
              onTabDragEnd={onTabDragEnd}
            />
          )
        })}

        {!zoomedId &&
          sashes.map((s) => (
            <PaneSash key={s.id} sash={s} box={box} paneGap={paneGap} colGap={colGap} />
          ))}
      </div>
    </div>
  )
}
