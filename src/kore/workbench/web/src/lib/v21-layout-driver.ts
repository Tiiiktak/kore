// Unified v2.1 Layout Mutation Driver (Web Workbench <-> Rust kore-daemon).
//
// Converges ALL Web layout mutations onto the backend v2.1 Object Model (`POST /api/v2/call/:method`)
// as the Single Source of Truth, while keeping 60fps optimistic local UI updates:
//   - Per-session serial FIFO queue (preserves exact causal ordering of rapid UI operations)
//   - Dynamic server-ID resolution inside queued tasks (so rapid Float -> Drag -> Close or
//     Split -> Config -> Close chains resolve newly minted `layer_id` / `block_id` seamlessly)
//   - Debounced continuous mutations (split sash drag, floating bounds drag, config edits)
//     with instant flush on pointer-up (`flush()`)
//   - Anti-bounce busy guard (`isSessionBusy(sessionId)`): prevents stale in-flight
//     `session_view_changed` snapshots from flashing back closed/moved panes while Web writes
//     are still in flight; reconciles cleanly once the queue drains (or immediately on error)
//   - Zero DOM / React / localStorage imports so `node --test` can unit-test every path directly.

import type {
  DropZone,
  FloatingPaneItem,
  PaneSplitNode,
  PaneTab,
  SplitDir,
  SplitPlace,
  TabGroup,
  Workspace,
} from './pane/types.ts'

export type V21RpcCaller = (
  method: string,
  params: Record<string, unknown>,
) => Promise<Record<string, unknown>>

export interface V21LayoutDriverDeps {
  callRpc: V21RpcCaller
  getViewport: () => { vw: number; vh: number }
  /** Called immediately when a server RPC mints a `block_id` for a locally created tab. */
  onStampBlockId?: (tabId: string, blockId: string, sessionId: string) => void
  /** Called immediately when `session.float_block` mints a `layer_id` for a floating pane. */
  onStampFloatLayer?: (floatingId: string, layerId: string, sessionId: string) => void
  /** Called whenever a write RPC returns a confirmed `revision` for `sessionId`. */
  onRevisionConfirmed?: (sessionId: string, revision: number) => void
  /** Called when a session's mutation queue + debounced writes become completely idle. */
  onQueueDrained?: (
    sessionId: string,
    info: { lastRevision: number; hadError: boolean },
  ) => void
  debounceMs?: number
}

export interface PlannedRpc {
  method: string
  params: Record<string, unknown>
}

export interface SplitBoundaryBlocks {
  direction: 'horizontal' | 'vertical'
  beforeBlockId: string
  afterBlockId: string
}

// ---------------------------------------------------------------------------
// Pure Helpers (unit-testable)
// ---------------------------------------------------------------------------

/** Extract the authoritative v2.1 `block_id` from any `PaneTab`, if present. */
export function getTabBlockId(tab: PaneTab | null | undefined): string | null {
  if (!tab || tab.kind === 'overview') return null
  const bid = typeof tab.blockId === 'string' ? tab.blockId.trim() : ''
  return bid || null
}

/**
 * Normalize pixel floating bounds `{x, y, w, h}` into fractional `[x, y, w, h]`
 * strictly satisfying Rust `BoundsInput::validate()`:
 *   finite, w > 0, h > 0, x >= 0, y >= 0, x + w <= 1, y + h <= 1.
 */
export function normalizeFloatBounds(
  rect: { x: number; y: number; w: number; h: number },
  viewport: { vw: number; vh: number },
): [number, number, number, number] {
  const vw = Math.max(320, Number.isFinite(viewport.vw) ? viewport.vw : 1280)
  const vh = Math.max(240, Number.isFinite(viewport.vh) ? viewport.vh : 800)
  const round4 = (n: number) => Math.round(n * 10_000) / 10_000

  let nw = Math.max(0.08, Math.min(1, (Number.isFinite(rect.w) ? rect.w : vw * 0.5) / vw))
  let nh = Math.max(0.08, Math.min(1, (Number.isFinite(rect.h) ? rect.h : vh * 0.5) / vh))
  let nx = Math.max(0, Math.min(1 - nw, (Number.isFinite(rect.x) ? rect.x : 0) / vw))
  let ny = Math.max(0, Math.min(1 - nh, (Number.isFinite(rect.y) ? rect.y : 0) / vh))

  nx = round4(nx)
  ny = round4(ny)
  nw = round4(nw)
  nh = round4(nh)
  if (nw <= 0) nw = 0.08
  if (nh <= 0) nh = 0.08
  if (nx + nw > 1) nx = Math.max(0, round4(1 - nw))
  if (ny + nh > 1) ny = Math.max(0, round4(1 - nh))
  if (nx + nw > 1) nw = round4(Math.max(0.05, 1 - nx))
  if (ny + nh > 1) nh = round4(Math.max(0.05, 1 - ny))
  return [nx, ny, nw, nh]
}

function firstBlockIdInSubtree(
  node: PaneSplitNode,
  groups: Record<string, TabGroup>,
  tabs: Record<string, PaneTab>,
  preferEnd: boolean,
  resolvedTabBlockIds?: Map<string, string>,
): string | null {
  if (node.type === 'group') {
    const g = groups[node.groupId]
    if (!g) return null
    const tid = g.activeTabId || g.tabIds[0]
    if (!tid) return null
    const tab = tabs[tid]
    return getTabBlockId(tab) ?? resolvedTabBlockIds?.get(tid) ?? null
  }
  const first = preferEnd ? node.b : node.a
  const second = preferEnd ? node.a : node.b
  return (
    firstBlockIdInSubtree(first, groups, tabs, preferEnd, resolvedTabBlockIds) ??
    firstBlockIdInSubtree(second, groups, tabs, preferEnd, resolvedTabBlockIds)
  )
}

function findSplitById(node: PaneSplitNode, splitId: string): Extract<PaneSplitNode, { type: 'split' }> | null {
  if (node.type === 'group') return null
  if (node.id === splitId) return node
  return findSplitById(node.a, splitId) ?? findSplitById(node.b, splitId)
}

/**
 * Locate split `splitId` and return one boundary `blockId` from its `before` (`a`) subtree
 * and one from its `after` (`b`) subtree so `session.resize_pane` (`resize_innermost_split`)
 * hits this exact split node.
 */
export function extractSplitBoundaryBlocks(
  root: PaneSplitNode,
  groups: Record<string, TabGroup>,
  tabs: Record<string, PaneTab>,
  splitId: string,
  resolvedTabBlockIds?: Map<string, string>,
): SplitBoundaryBlocks | null {
  const split = findSplitById(root, splitId)
  if (!split) return null
  const beforeBlockId = firstBlockIdInSubtree(split.a, groups, tabs, true, resolvedTabBlockIds)
  const afterBlockId = firstBlockIdInSubtree(split.b, groups, tabs, false, resolvedTabBlockIds)
  if (!beforeBlockId || !afterBlockId || beforeBlockId === afterBlockId) return null
  return {
    direction: split.dir === 'row' ? 'horizontal' : 'vertical',
    beforeBlockId,
    afterBlockId,
  }
}

/**
 * Plan the exact v2.1 RPC calls to remove closed tabs from the backend Object Model:
 *   - Persistent terminal (`kind === 'terminal' && !ephemeral`) -> `session.detach_block`
 *     (removes from window layout WITHOUT terminating the background PTY process!)
 *   - Non-terminal (`browser` / `files`) or ephemeral terminal -> `block.close`
 *     (cleanly deletes the panel/ephemeral block from both window and object model)
 */
export function planCloseTabsRpc(
  sessionId: string,
  tabs: PaneTab[],
  resolvedTabBlockIds?: Map<string, string>,
): PlannedRpc[] {
  if (!sessionId || tabs.length === 0) return []
  const seen = new Set<string>()
  const out: PlannedRpc[] = []
  for (const tab of tabs) {
    const blockId = getTabBlockId(tab) ?? resolvedTabBlockIds?.get(tab.id) ?? null
    if (!blockId || seen.has(blockId)) continue
    seen.add(blockId)
    if (tab.kind === 'terminal' && !tab.ephemeral) {
      out.push({
        method: 'session.detach_block',
        params: { session_id: sessionId, block_id: blockId },
      })
    } else {
      out.push({
        method: 'block.close',
        params: { session_id: sessionId, block_id: blockId },
      })
    }
  }
  return out
}

/** Build the v2.1 `panel_config` object for a non-terminal tab. */
export function buildPanelConfigForTab(tab: PaneTab): Record<string, unknown> | null {
  if (tab.kind === 'browser') {
    const cfg: Record<string, unknown> = { url: tab.url || '' }
    if (tab.title) cfg.title = tab.title
    return cfg
  }
  if (tab.kind === 'files') {
    const cfg: Record<string, unknown> = { path: tab.path || tab.root || '' }
    if (tab.selectedFile) cfg.selected_file = tab.selectedFile
    return cfg
  }
  return null
}

/** Map a Web `DropZone` (non-center) to v2.1 `{ direction, side }`. */
export function dropZoneToV21DirSide(
  zone: Exclude<DropZone, 'center'>,
): { direction: 'horizontal' | 'vertical'; side: 'before' | 'after' } {
  switch (zone) {
    case 'left':
      return { direction: 'horizontal', side: 'before' }
    case 'right':
      return { direction: 'horizontal', side: 'after' }
    case 'top':
      return { direction: 'vertical', side: 'before' }
    case 'bottom':
      return { direction: 'vertical', side: 'after' }
  }
}

export function dirPlaceToV21(
  dir: SplitDir,
  place: SplitPlace,
): { direction: 'horizontal' | 'vertical'; side: 'before' | 'after' } {
  return {
    direction: dir === 'row' ? 'horizontal' : 'vertical',
    side: place === 'before' ? 'before' : 'after',
  }
}

// ---------------------------------------------------------------------------
// Stateful Driver
// ---------------------------------------------------------------------------

interface DebouncedEntry {
  sessionId: string
  timer: ReturnType<typeof setTimeout>
  run: () => void
}

export interface V21LayoutDriver {
  /** True while a session has in-flight RPCs or pending debounced layout writes. */
  isSessionBusy(sessionId: string): boolean
  /** Flush any pending debounced writes (e.g. on sash/floating pointer-up). */
  flush(sessionId?: string): void
  /** Clear all state (useful for tests/reset). */
  reset(): void

  syncCloseTabs(sessionId: string | undefined, tabs: PaneTab[]): void
  syncCloseFloating(item: FloatingPaneItem): void
  syncCloseWorkspace(ws: Workspace, tabs: PaneTab[]): void

  syncSplitResize(
    sessionId: string | undefined,
    root: PaneSplitNode,
    groups: Record<string, TabGroup>,
    tabs: Record<string, PaneTab>,
    splitId: string,
    ratio: number,
    opts?: { immediate?: boolean },
  ): void

  syncZoom(
    sessionId: string | undefined,
    windowId: string | undefined,
    nextZoomedTab: PaneTab | null,
    prevZoomedTab: PaneTab | null,
  ): void

  syncSwapBlocks(
    sessionId: string | undefined,
    tabA: PaneTab | null | undefined,
    tabB: PaneTab | null | undefined,
  ): void

  syncMoveBlock(
    sessionId: string | undefined,
    movingTab: PaneTab | null | undefined,
    anchorTab: PaneTab | null | undefined,
    dir: SplitDir,
    place: SplitPlace,
    ratio?: number,
  ): void

  syncCreateSplitTab(
    sessionId: string | undefined,
    anchorTab: PaneTab | null | undefined,
    newTab: PaneTab,
    dir: SplitDir,
    place: SplitPlace,
    opts?: { ratio?: number; focus?: boolean },
  ): void

  syncFloatTab(
    sessionId: string | undefined,
    tab: PaneTab,
    floatingId: string,
    rect: { x: number; y: number; w: number; h: number },
  ): void

  syncDockFloating(
    item: FloatingPaneItem,
    targetSessionId: string | undefined,
    anchorTab: PaneTab | null | undefined,
  ): void

  syncFloatingBounds(
    item: FloatingPaneItem,
    opts?: { immediate?: boolean },
  ): void

  syncFloatingState(
    item: FloatingPaneItem,
    minimized: boolean,
  ): void

  syncFloatingRaise(item: FloatingPaneItem): void

  syncTabConfig(
    sessionId: string | undefined,
    tab: PaneTab,
    opts?: { immediate?: boolean },
  ): void

  syncRenameWorkspace(
    sessionId: string | undefined,
    windowId: string | undefined,
    title: string | undefined,
  ): void
}

export function createV21LayoutDriver(deps: V21LayoutDriverDeps): V21LayoutDriver {
  const debounceMs = Math.max(0, deps.debounceMs ?? 140)
  const queues = new Map<string, Promise<void>>()
  const inFlight = new Map<string, number>()
  const hadErrorMap = new Map<string, boolean>()
  const lastRevMap = new Map<string, number>()
  const debounced = new Map<string, DebouncedEntry>()
  const resolvedTabBlockIds = new Map<string, string>()
  const resolvedFloatLayers = new Map<string, { sessionId: string; layerId: string }>()

  function hasPendingDebouncedForSession(sessionId: string): boolean {
    for (const entry of debounced.values()) {
      if (entry.sessionId === sessionId) return true
    }
    return false
  }

  function resolveTabBlockId(tab: PaneTab | null | undefined): string | null {
    if (!tab) return null
    return getTabBlockId(tab) ?? resolvedTabBlockIds.get(tab.id) ?? null
  }

  function resolveFloatLayer(item: FloatingPaneItem): { sessionId: string; layerId: string } | null {
    if (item.v21SessionId && item.v21LayerId) {
      return { sessionId: item.v21SessionId, layerId: item.v21LayerId }
    }
    return resolvedFloatLayers.get(item.id) ?? null
  }

  function recordRevision(sessionId: string, res: Record<string, unknown> | null | undefined): void {
    const rev = typeof res?.revision === 'number' && Number.isFinite(res.revision) ? res.revision : 0
    if (rev > 0) {
      const prev = lastRevMap.get(sessionId) ?? 0
      if (rev > prev) lastRevMap.set(sessionId, rev)
      deps.onRevisionConfirmed?.(sessionId, rev)
    }
  }

  function enqueue(sessionId: string, task: () => Promise<void>): void {
    if (!sessionId) return
    inFlight.set(sessionId, (inFlight.get(sessionId) ?? 0) + 1)
    const prev = queues.get(sessionId) ?? Promise.resolve()
    const next = prev
      .then(async () => {
        try {
          await task()
        } catch {
          hadErrorMap.set(sessionId, true)
        }
      })
      .finally(() => {
        const rem = Math.max(0, (inFlight.get(sessionId) ?? 1) - 1)
        if (rem === 0) {
          inFlight.delete(sessionId)
          if (queues.get(sessionId) === next) {
            queues.delete(sessionId)
          }
          if (!hasPendingDebouncedForSession(sessionId)) {
            const hadErr = hadErrorMap.get(sessionId) === true
            const lastRev = lastRevMap.get(sessionId) ?? 0
            hadErrorMap.delete(sessionId)
            deps.onQueueDrained?.(sessionId, { lastRevision: lastRev, hadError: hadErr })
          }
        } else {
          inFlight.set(sessionId, rem)
        }
      })
    queues.set(sessionId, next)
  }

  function scheduleDebounced(
    key: string,
    sessionId: string,
    fn: () => void,
    immediate?: boolean,
  ): void {
    const prev = debounced.get(key)
    if (prev) {
      clearTimeout(prev.timer)
      debounced.delete(key)
    }
    if (immediate || debounceMs === 0) {
      fn()
      return
    }
    const timer = setTimeout(() => {
      debounced.delete(key)
      fn()
    }, debounceMs)
    debounced.set(key, { sessionId, timer, run: fn })
  }

  function flush(sessionId?: string): void {
    const toRun: DebouncedEntry[] = []
    for (const [k, entry] of debounced.entries()) {
      if (!sessionId || entry.sessionId === sessionId) {
        clearTimeout(entry.timer)
        debounced.delete(k)
        toRun.push(entry)
      }
    }
    for (const entry of toRun) {
      entry.run()
    }
  }

  return {
    isSessionBusy(sessionId: string): boolean {
      if (!sessionId) return false
      return (inFlight.get(sessionId) ?? 0) > 0 || hasPendingDebouncedForSession(sessionId)
    },

    flush,

    reset(): void {
      for (const entry of debounced.values()) clearTimeout(entry.timer)
      debounced.clear()
      queues.clear()
      inFlight.clear()
      hadErrorMap.clear()
      lastRevMap.clear()
      resolvedTabBlockIds.clear()
      resolvedFloatLayers.clear()
    },

    syncCloseTabs(sessionId: string | undefined, tabs: PaneTab[]): void {
      if (!sessionId || tabs.length === 0) return
      // Cancel any pending debounced config writes for closing tabs
      for (const t of tabs) {
        const bid = resolveTabBlockId(t)
        if (bid) {
          const dk = `${sessionId}:cfg:${bid}`
          const existing = debounced.get(dk)
          if (existing) {
            clearTimeout(existing.timer)
            debounced.delete(dk)
          }
        }
      }
      enqueue(sessionId, async () => {
        const ops = planCloseTabsRpc(sessionId, tabs, resolvedTabBlockIds)
        for (const op of ops) {
          const res = await deps.callRpc(op.method, op.params)
          recordRevision(sessionId, res)
        }
      })
    },

    syncCloseFloating(item: FloatingPaneItem): void {
      const sessionId = item.v21SessionId || resolvedFloatLayers.get(item.id)?.sessionId
      if (!sessionId) return
      const dk = `${sessionId}:layer:${item.id}`
      const existing = debounced.get(dk)
      if (existing) {
        clearTimeout(existing.timer)
        debounced.delete(dk)
      }
      enqueue(sessionId, async () => {
        const ops = planCloseTabsRpc(sessionId, [item.tab], resolvedTabBlockIds)
        for (const op of ops) {
          const res = await deps.callRpc(op.method, op.params)
          recordRevision(sessionId, res)
        }
        resolvedFloatLayers.delete(item.id)
      })
    },

    syncCloseWorkspace(ws: Workspace, tabs: PaneTab[]): void {
      const sessionId = ws.v21SessionId
      if (!sessionId) return
      // Flush or drop pending debounced ops for this workspace's tabs, then detach/close all blocks.
      // Once the last block leaves the window, the daemon automatically closes the empty window
      // WITHOUT killing persistent terminals or triggering destructive 2FA challenges!
      enqueue(sessionId, async () => {
        const ops = planCloseTabsRpc(sessionId, tabs, resolvedTabBlockIds)
        for (const op of ops) {
          const res = await deps.callRpc(op.method, op.params)
          recordRevision(sessionId, res)
        }
      })
    },

    syncSplitResize(
      sessionId: string | undefined,
      root: PaneSplitNode,
      groups: Record<string, TabGroup>,
      tabs: Record<string, PaneTab>,
      splitId: string,
      ratio: number,
      opts?: { immediate?: boolean },
    ): void {
      if (!sessionId || !Number.isFinite(ratio)) return
      const clamped = Math.max(0.05, Math.min(0.95, ratio))
      const key = `${sessionId}:split:${splitId}`
      scheduleDebounced(
        key,
        sessionId,
        () => {
          enqueue(sessionId, async () => {
            const bounds = extractSplitBoundaryBlocks(
              root,
              groups,
              tabs,
              splitId,
              resolvedTabBlockIds,
            )
            if (!bounds) return
            const res = await deps.callRpc('session.resize_pane', {
              session_id: sessionId,
              direction: bounds.direction,
              before_block_id: bounds.beforeBlockId,
              after_block_id: bounds.afterBlockId,
              ratio: clamped,
            })
            recordRevision(sessionId, res)
          })
        },
        opts?.immediate,
      )
    },

    syncZoom(
      sessionId: string | undefined,
      windowId: string | undefined,
      nextZoomedTab: PaneTab | null,
      prevZoomedTab: PaneTab | null,
    ): void {
      if (!sessionId) return
      enqueue(sessionId, async () => {
        if (nextZoomedTab) {
          const bid = resolveTabBlockId(nextZoomedTab)
          if (!bid) return
          const res = await deps.callRpc('session.zoom_block', {
            session_id: sessionId,
            block_id: bid,
            zoom: true,
          })
          recordRevision(sessionId, res)
        } else {
          const prevBid = resolveTabBlockId(prevZoomedTab)
          if (!prevBid && !windowId) return
          const params: Record<string, unknown> = {
            session_id: sessionId,
            zoom: false,
          }
          if (prevBid) params.block_id = prevBid
          else if (windowId) params.window_id = windowId
          const res = await deps.callRpc('session.zoom_block', params)
          recordRevision(sessionId, res)
        }
      })
    },

    syncSwapBlocks(
      sessionId: string | undefined,
      tabA: PaneTab | null | undefined,
      tabB: PaneTab | null | undefined,
    ): void {
      if (!sessionId || !tabA || !tabB) return
      enqueue(sessionId, async () => {
        const bidA = resolveTabBlockId(tabA)
        const bidB = resolveTabBlockId(tabB)
        if (!bidA || !bidB || bidA === bidB) return
        const res = await deps.callRpc('session.swap_blocks', {
          session_id: sessionId,
          block_id: bidA,
          other_block_id: bidB,
        })
        recordRevision(sessionId, res)
      })
    },

    syncMoveBlock(
      sessionId: string | undefined,
      movingTab: PaneTab | null | undefined,
      anchorTab: PaneTab | null | undefined,
      dir: SplitDir,
      place: SplitPlace,
      ratio?: number,
    ): void {
      if (!sessionId || !movingTab || !anchorTab) return
      const { direction, side } = dirPlaceToV21(dir, place)
      enqueue(sessionId, async () => {
        const bid = resolveTabBlockId(movingTab)
        const anchorId = resolveTabBlockId(anchorTab)
        if (!bid || !anchorId || bid === anchorId) return
        const params: Record<string, unknown> = {
          session_id: sessionId,
          block_id: bid,
          anchor_block_id: anchorId,
          direction,
          side,
        }
        if (typeof ratio === 'number' && Number.isFinite(ratio) && ratio > 0 && ratio < 1) {
          params.ratio = ratio
        }
        const res = await deps.callRpc('session.move_block', params)
        recordRevision(sessionId, res)
      })
    },

    syncCreateSplitTab(
      sessionId: string | undefined,
      anchorTab: PaneTab | null | undefined,
      newTab: PaneTab,
      dir: SplitDir,
      place: SplitPlace,
      opts?: { ratio?: number; focus?: boolean },
    ): void {
      if (!sessionId || !anchorTab) return
      const { direction, side } = dirPlaceToV21(dir, place)
      enqueue(sessionId, async () => {
        const anchorId = resolveTabBlockId(anchorTab)
        if (!anchorId) return
        const existingBid = resolveTabBlockId(newTab)
        if (existingBid) {
          if (existingBid === anchorId) return
          const params: Record<string, unknown> = {
            session_id: sessionId,
            block_id: existingBid,
            anchor_block_id: anchorId,
            direction,
            side,
          }
          if (typeof opts?.ratio === 'number' && opts.ratio > 0 && opts.ratio < 1) {
            params.ratio = opts.ratio
          }
          const res = await deps.callRpc('session.move_block', params)
          recordRevision(sessionId, res)
          return
        }
        if (newTab.kind !== 'browser' && newTab.kind !== 'files') return
        const panelConfig = buildPanelConfigForTab(newTab)
        const params: Record<string, unknown> = {
          session_id: sessionId,
          anchor_id: anchorId,
          direction,
          side,
          flavor: newTab.kind === 'browser' ? 'browser' : 'file',
          ...(panelConfig ? { panel_config: panelConfig } : {}),
          ...(newTab.kind === 'browser' && newTab.title ? { label: newTab.title } : {}),
          ...(typeof opts?.ratio === 'number' && opts.ratio > 0 && opts.ratio < 1
            ? { ratio: opts.ratio }
            : {}),
          focus: opts?.focus !== false,
        }
        const res = await deps.callRpc('session.new_split', params)
        recordRevision(sessionId, res)
        const blockIds = Array.isArray(res?.block_ids) ? res.block_ids : []
        const minted = typeof blockIds[0] === 'string' && blockIds[0] ? blockIds[0] : ''
        if (minted) {
          resolvedTabBlockIds.set(newTab.id, minted)
          deps.onStampBlockId?.(newTab.id, minted, sessionId)
        }
      })
    },

    syncFloatTab(
      sessionId: string | undefined,
      tab: PaneTab,
      floatingId: string,
      rect: { x: number; y: number; w: number; h: number },
    ): void {
      if (!sessionId) return
      const bounds = normalizeFloatBounds(rect, deps.getViewport())
      enqueue(sessionId, async () => {
        const bid = resolveTabBlockId(tab)
        if (!bid) return
        const res = await deps.callRpc('session.float_block', {
          session_id: sessionId,
          block_id: bid,
          bounds,
        })
        recordRevision(sessionId, res)
        const layerId = typeof res?.layer_id === 'string' ? res.layer_id : ''
        if (layerId) {
          resolvedFloatLayers.set(floatingId, { sessionId, layerId })
          deps.onStampFloatLayer?.(floatingId, layerId, sessionId)
        }
      })
    },

    syncDockFloating(
      item: FloatingPaneItem,
      targetSessionId: string | undefined,
      anchorTab: PaneTab | null | undefined,
    ): void {
      const sessionId =
        item.v21SessionId || resolvedFloatLayers.get(item.id)?.sessionId || targetSessionId
      if (!sessionId || !anchorTab) return
      enqueue(sessionId, async () => {
        const bid = resolveTabBlockId(item.tab)
        const anchorId = resolveTabBlockId(anchorTab)
        if (!bid || !anchorId || bid === anchorId) return
        const res = await deps.callRpc('session.move_block', {
          session_id: sessionId,
          block_id: bid,
          anchor_block_id: anchorId,
          direction: 'horizontal',
          side: 'after',
          ratio: 0.5,
        })
        recordRevision(sessionId, res)
        resolvedFloatLayers.delete(item.id)
      })
    },

    syncFloatingBounds(
      item: FloatingPaneItem,
      opts?: { immediate?: boolean },
    ): void {
      const sessionId = item.v21SessionId || resolvedFloatLayers.get(item.id)?.sessionId
      if (!sessionId) return
      const bounds = normalizeFloatBounds(item, deps.getViewport())
      const key = `${sessionId}:layer:${item.id}`
      scheduleDebounced(
        key,
        sessionId,
        () => {
          enqueue(sessionId, async () => {
            const target = resolveFloatLayer(item)
            if (!target) return
            const res = await deps.callRpc('session.resize_layer', {
              session_id: target.sessionId,
              layer_id: target.layerId,
              bounds,
            })
            recordRevision(target.sessionId, res)
          })
        },
        opts?.immediate,
      )
    },

    syncFloatingState(item: FloatingPaneItem, minimized: boolean): void {
      const sessionId = item.v21SessionId || resolvedFloatLayers.get(item.id)?.sessionId
      if (!sessionId) return
      enqueue(sessionId, async () => {
        const target = resolveFloatLayer(item)
        if (!target) return
        const res = await deps.callRpc('session.set_layer_state', {
          session_id: target.sessionId,
          layer_id: target.layerId,
          state: minimized ? 'minimized' : 'normal',
        })
        recordRevision(target.sessionId, res)
      })
    },

    syncFloatingRaise(item: FloatingPaneItem): void {
      const sessionId = item.v21SessionId || resolvedFloatLayers.get(item.id)?.sessionId
      if (!sessionId) return
      enqueue(sessionId, async () => {
        const target = resolveFloatLayer(item)
        if (!target) return
        if (item.minimized) {
          const r1 = await deps.callRpc('session.set_layer_state', {
            session_id: target.sessionId,
            layer_id: target.layerId,
            state: 'normal',
          })
          recordRevision(target.sessionId, r1)
        }
        const res = await deps.callRpc('session.raise_layer', {
          session_id: target.sessionId,
          layer_id: target.layerId,
        })
        recordRevision(target.sessionId, res)
      })
    },

    syncTabConfig(
      sessionId: string | undefined,
      tab: PaneTab,
      opts?: { immediate?: boolean },
    ): void {
      if (!sessionId) return
      const cfg = buildPanelConfigForTab(tab)
      if (!cfg) return
      const bidHint = resolveTabBlockId(tab) || tab.id
      const key = `${sessionId}:cfg:${bidHint}`
      scheduleDebounced(
        key,
        sessionId,
        () => {
          enqueue(sessionId, async () => {
            const bid = resolveTabBlockId(tab)
            if (!bid) return
            const res = await deps.callRpc('session.set_block_config', {
              session_id: sessionId,
              block_id: bid,
              panel_config: cfg,
              merge: true,
            })
            recordRevision(sessionId, res)
          })
        },
        opts?.immediate,
      )
    },

    syncRenameWorkspace(
      sessionId: string | undefined,
      windowId: string | undefined,
      title: string | undefined,
    ): void {
      if (!sessionId || !windowId) return
      enqueue(sessionId, async () => {
        const res = await deps.callRpc('session.set_window_label', {
          session_id: sessionId,
          window_id: windowId,
          label: title ?? '',
        })
        recordRevision(sessionId, res)
      })
    },
  }
}
