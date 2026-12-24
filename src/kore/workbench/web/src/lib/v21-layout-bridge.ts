// Pure, unit-testable v2.1 Object Model -> PaneState layout bridge & WS client.reply helpers.
//
// Zero DOM / React / localStorage / Vite-alias dependencies so Node `node --test` can execute
// comprehensive regression tests directly against this module.

import type {
  BrowserPaneTab,
  FilesPaneTab,
  FloatingPaneItem,
  PaneSplitNode,
  PaneState,
  PaneTab,
  SplitDir,
  TabGroup,
  TerminalPaneTab,
  Workspace,
  WorkspaceLayout,
} from './pane/types.ts'
import { listGroupIds } from './pane/tree.ts'
import type { Roster, Session } from './types.ts'

// ---------------------------------------------------------------------------
// v2.1 Object Model Wire Shapes (matching v2/crates/kore-proto/src/object_model.rs)
// ---------------------------------------------------------------------------

export interface V21BlockView {
  block_id: string
  label?: string
  creator_name?: string
  flavor?: string
  host_id?: string
  owner?: string | null
  reachable?: boolean | null
  node_id?: string | null
  panel_config?: Record<string, unknown> | null
}

export interface V21ViewSplit {
  split_id?: string
  direction: 'horizontal' | 'vertical' | string
  ratio: number
  before: V21ViewLayoutNode
  after: V21ViewLayoutNode
}

export interface V21ViewLayoutNode {
  rect?: [number, number, number, number]
  block_id?: string | null
  split?: V21ViewSplit | null
}

export interface V21LayerView {
  layer_id: string
  kind: 'tiled' | 'floating' | string
  bounds?: [number, number, number, number]
  layout?: V21ViewLayoutNode | null
  blocks?: V21BlockView[]
  state?: 'normal' | 'minimized' | string | null
}

export interface V21WindowView {
  window_id: string
  label?: string
  focused_block_id?: string | null
  layers?: V21LayerView[]
  tiled_zoomed_block_id?: string | null
  zoomed_block_id?: string | null
}

export interface V21SessionView {
  revision: number
  session_id: string
  label?: string
  active_window_id?: string | null
  windows?: V21WindowView[]
}

export interface V21AttachedSession {
  session: { session_id: string; label?: string }
  view: V21SessionView
}

export interface V21BootstrapPayload {
  client_id?: string
  selected_session?: V21AttachedSession | null
  attached_sessions?: V21AttachedSession[] | null
  attach_all?: {
    sessions?: Array<{ session_id?: string }>
  } | null
}

export interface V21FocusSnapshot {
  windowId: string | null
  blockId: string | null
  zoomedBlockId?: string | null
  windowZoomedBlocks?: Record<string, string | null>
}

export interface V21ClientPerformPayload {
  call_id: string
  action: string
  args: Record<string, unknown>
  origin?: string
  session_id?: string
  block_id?: string
  requested_by?: string
  timeout_ms?: number
}

export interface V21PromptOption {
  value: string
  label: string
  description?: string
}

export interface V21ClientPromptRequest {
  call_id: string
  title: string
  message: string
  kind?: string
  details?: unknown
  options?: V21PromptOption[]
  session_id?: string
  blocks?: string[]
  agents?: string[]
  timeout_ms?: number
  deadlineAt?: number
  raw?: Record<string, unknown>
}

export interface V21ClientPromptEnded {
  call_id: string
  reason: string
}

export interface V21ClientReplyFrame {
  t: 'request'
  id: string
  method: 'client.reply'
  payload:
    | { call_id: string; result: unknown }
    | { call_id: string; error: { code: string; message: string } }
}

export type ParsedV21Event =
  | { kind: 'client_perform_requested'; data: V21ClientPerformPayload }
  | { kind: 'client_prompt_requested'; data: V21ClientPromptRequest }
  | { kind: 'client_prompt_ended'; data: V21ClientPromptEnded }
  | { kind: 'session_created'; session_id: string }
  | { kind: 'session_destroyed'; session_id: string }
  | {
      kind: 'session_event'
      sessionId: string
      eventType: string
      eventPayload: Record<string, unknown>
    }
  | { kind: 'other'; outerType: string; payload: unknown }

export type SplitDirection4 = 'right' | 'down' | 'left' | 'up'

export type ParsedAppOpenTarget =
  | { kind: 'external'; url: string }
  | { kind: 'browser'; url: string; split: SplitDirection4; focus: boolean }
  | {
      kind: 'files'
      node_ip: string
      root: string
      path: string
      selectedFile?: string
      split: SplitDirection4
      focus: boolean
    }
  | { kind: 'invalid'; message: string }

// ---------------------------------------------------------------------------
// Pure Helpers
// ---------------------------------------------------------------------------

const FLOAT_Z_MIN = 31
const FLOAT_Z_MAX = 38
const FLOAT_MARGIN = 8

const BROWSER_FLAVORS = new Set(['browser', 'web', 'kore.browser', 'kore.browser.view'])
const FILE_FLAVORS = new Set(['file', 'files', 'kore.file', 'kore.file.browser'])
const VALID_SPLIT4 = new Set<SplitDirection4>(['right', 'down', 'left', 'up'])

/** Pure URL normalizer matching `normUrl` in `lib/wm/web.ts` (rejecting non-http(s) schemes). */
export function normalizePanelUrl(raw: unknown): string {
  let u = typeof raw === 'string' ? raw.trim() : ''
  if (!u) return ''
  // Reject dangerous or non-HTTP explicit schemes (e.g. javascript:, data:, vbscript:, file:)
  if (/^[a-z][a-z0-9+.-]*:/i.test(u) && !/^https?:\/\//i.test(u)) {
    const portOnly = u.match(/^:?(\d{2,5})(\/.*)?$/)
    if (!portOnly && !/^[a-z0-9.-]+:\d{1,5}(\/.*)?$/i.test(u)) {
      return ''
    }
  }
  const port = u.match(/^:?(\d{2,5})(\/.*)?$/)
  if (port) u = 'http://localhost:' + port[1] + (port[2] || '')
  else if (!/^https?:\/\//i.test(u)) u = 'http://' + u
  try {
    const parsed = new URL(u)
    if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') return ''
    return parsed.host ? parsed.href : ''
  } catch {
    return ''
  }
}

export function classifyBlockKind(
  block: Pick<V21BlockView, 'creator_name' | 'flavor'>,
): 'terminal' | 'browser' | 'files' {
  const creator = (block.creator_name || '').trim().toLowerCase()
  const flavor = (block.flavor || '').trim().toLowerCase()
  if (creator === 'kore.browser' || BROWSER_FLAVORS.has(flavor)) return 'browser'
  if (creator === 'kore.file' || FILE_FLAVORS.has(flavor)) return 'files'
  return 'terminal'
}

function stripSessionPrefix(name: string, prefix: string): string {
  return prefix && name.startsWith(prefix) ? name.slice(prefix.length) : name
}

function parentDirOf(rawPath: string): string {
  const cleaned = rawPath.replace(/\/+$/, '')
  if (!cleaned || cleaned === '/') return '/'
  const idx = cleaned.lastIndexOf('/')
  if (idx <= 0) return '/'
  return cleaned.slice(0, idx)
}

function looksLikeFilePath(rawPath: string): boolean {
  if (!rawPath || rawPath.endsWith('/')) return false
  const slash = rawPath.lastIndexOf('/')
  const base = slash >= 0 ? rawPath.slice(slash + 1) : rawPath
  if (!base || base === '.' || base === '..') return false
  const dot = base.lastIndexOf('.')
  return dot > 0 && dot < base.length - 1
}

function clampRatio(r: unknown): number {
  if (typeof r !== 'number' || !Number.isFinite(r)) return 0.5
  return Math.max(0.08, Math.min(0.92, r))
}

function clampFloatPx(
  bounds: [number, number, number, number] | undefined,
  viewport: { vw: number; vh: number },
  fallbackIndex: number,
): { x: number; y: number; w: number; h: number } {
  const vw = Math.max(320, viewport.vw)
  const vh = Math.max(240, viewport.vh)
  const maxW = Math.max(240, vw - FLOAT_MARGIN * 2)
  const maxH = Math.max(180, vh - FLOAT_MARGIN * 2)
  const minW = Math.min(300, maxW)
  const minH = Math.min(200, maxH)

  let rawX: number
  let rawY: number
  let rawW: number
  let rawH: number
  if (
    Array.isArray(bounds) &&
    bounds.length === 4 &&
    bounds.every((n) => typeof n === 'number' && Number.isFinite(n))
  ) {
    const [bx, by, bw, bh] = bounds
    const normalized = bx >= -0.01 && by >= -0.01 && bw <= 1.01 && bh <= 1.01
    if (normalized) {
      rawX = bx * vw
      rawY = by * vh
      rawW = bw * vw
      rawH = bh * vh
    } else {
      rawX = bx
      rawY = by
      rawW = bw
      rawH = bh
    }
  } else {
    const offset = (fallbackIndex % 5) * 24
    rawW = Math.min(720, Math.max(minW, Math.round(vw * 0.48)))
    rawH = Math.min(500, Math.max(minH, Math.round(vh * 0.54)))
    rawX = Math.round((vw - rawW) / 2) + offset
    rawY = Math.round((vh - rawH) / 2) + offset
  }

  const w = Math.max(minW, Math.min(maxW, Math.round(rawW)))
  const h = Math.max(minH, Math.min(maxH, Math.round(rawH)))
  const maxX = Math.max(FLOAT_MARGIN, vw - w - FLOAT_MARGIN)
  const maxY = Math.max(FLOAT_MARGIN, vh - h - FLOAT_MARGIN)
  const x = Math.max(FLOAT_MARGIN, Math.min(maxX, Math.round(rawX)))
  const y = Math.max(FLOAT_MARGIN, Math.min(maxY, Math.round(rawY)))
  return { x, y, w, h }
}

function normalizeZIndexes(panes: FloatingPaneItem[]): FloatingPaneItem[] {
  if (panes.length === 0) return panes
  const span = FLOAT_Z_MAX - FLOAT_Z_MIN
  const total = panes.length
  return panes.map((p, idx) => {
    const z =
      total <= span + 1
        ? FLOAT_Z_MIN + idx
        : FLOAT_Z_MIN + Math.round((idx / Math.max(1, total - 1)) * span)
    const clamped = Math.max(FLOAT_Z_MIN, Math.min(FLOAT_Z_MAX, z))
    return p.zIndex === clamped ? p : { ...p, zIndex: clamped }
  })
}

function normalizeZoom(root: PaneSplitNode, zoomed: string | null): string | null {
  if (!zoomed) return null
  const ids = listGroupIds(root)
  return ids.length > 1 && ids.includes(zoomed) ? zoomed : null
}

function tabBlockId(tab: PaneTab): string | undefined {
  return tab.kind === 'overview' ? undefined : tab.blockId
}

function asRecord(v: unknown): Record<string, unknown> | null {
  return v && typeof v === 'object' && !Array.isArray(v) ? (v as Record<string, unknown>) : null
}

function pickString(obj: Record<string, unknown> | null | undefined, ...keys: string[]): string | undefined {
  if (!obj) return undefined
  for (const k of keys) {
    const v = obj[k]
    if (typeof v === 'string' && v.trim().length > 0) return v.trim()
  }
  return undefined
}

function pickStringArray(obj: Record<string, unknown> | null | undefined, ...keys: string[]): string[] | undefined {
  if (!obj) return undefined
  for (const k of keys) {
    const v = obj[k]
    if (Array.isArray(v)) {
      const list = v
        .map((item) => {
          if (typeof item === 'string') return item.trim()
          const r = asRecord(item)
          if (!r) return ''
          return (
            pickString(r, 'label', 'name', 'block_id', 'id', 'title') || ''
          )
        })
        .filter(Boolean)
      if (list.length > 0) return list
    }
  }
  return undefined
}

function normalizePromptOptions(raw: unknown): V21PromptOption[] | undefined {
  if (!Array.isArray(raw) || raw.length === 0) return undefined
  const out: V21PromptOption[] = []
  for (const item of raw) {
    if (typeof item === 'string' && item.trim()) {
      out.push({ value: item.trim(), label: item.trim() })
    } else {
      const r = asRecord(item)
      if (!r) continue
      const val = pickString(r, 'value', 'id', 'key', 'label')
      const label = pickString(r, 'label', 'title', 'value', 'id')
      if (val && label) {
        out.push({
          value: val,
          label,
          ...(pickString(r, 'description', 'desc') ? { description: pickString(r, 'description', 'desc') } : {}),
        })
      }
    }
  }
  return out.length > 0 ? out : undefined
}

// ---------------------------------------------------------------------------
// Focus Diff Detection
// ---------------------------------------------------------------------------

export function extractFocusSnapshot(view: V21SessionView): V21FocusSnapshot {
  const windows = Array.isArray(view.windows) ? view.windows : []
  const activeWinId =
    typeof view.active_window_id === 'string' && view.active_window_id
      ? view.active_window_id
      : windows[0]?.window_id ?? null
  const activeWin =
    windows.find((w) => w.window_id === activeWinId) ?? windows[0] ?? null
  const focusedBlockId =
    typeof activeWin?.focused_block_id === 'string' && activeWin.focused_block_id
      ? activeWin.focused_block_id
      : null
  const zoomedBlockId = activeWin?.zoomed_block_id || activeWin?.tiled_zoomed_block_id || null
  const windowZoomedBlocks: Record<string, string | null> = {}
  for (const w of windows) {
    if (w?.window_id) {
      windowZoomedBlocks[w.window_id] = w.zoomed_block_id || w.tiled_zoomed_block_id || null
    }
  }
  return {
    windowId: activeWinId,
    blockId: focusedBlockId,
    zoomedBlockId,
    windowZoomedBlocks,
  }
}

/**
 * Returns `true` ONLY when `active_window_id` or `focused_block_id` actually changed
 * relative to `prevFocus`. When `prevFocus` is absent (initial bootstrap seed), returns `false`
 * so connecting or reconnecting never unexpectedly steals keyboard focus.
 */
export function computeShouldApplyFocus(
  prevFocus: V21FocusSnapshot | null | undefined,
  nextView: V21SessionView,
): boolean {
  if (!prevFocus) return false
  const next = extractFocusSnapshot(nextView)
  return prevFocus.windowId !== next.windowId || prevFocus.blockId !== next.blockId
}

// ---------------------------------------------------------------------------
// SessionView Reconciliation -> PaneState (Zero-Unmount, Focus-Safe)
// ---------------------------------------------------------------------------

export interface ReconcileSessionViewOptions {
  applyFocus?: boolean
  isBootstrap?: boolean
  prevFocus?: V21FocusSnapshot | null
  viewport?: { vw: number; vh: number }
  allocateId?: (prefix: string) => string
}

export interface ReconcileSessionViewResult {
  state: PaneState
  changed: boolean
  matchedBlockIds: string[]
  addedTerminalKeys: string[]
}

function collectLayoutBlockIds(node: V21ViewLayoutNode | null | undefined, out: string[] = []): string[] {
  if (!node) return out
  if (typeof node.block_id === 'string' && node.block_id) {
    out.push(node.block_id)
  } else if (node.split) {
    collectLayoutBlockIds(node.split.before, out)
    collectLayoutBlockIds(node.split.after, out)
  }
  return out
}

function resolveNodeLabel(nodeIp: string, roster: Roster | null): string | undefined {
  if (!nodeIp || !roster) return undefined
  const custom = roster.labels?.nodes?.[nodeIp]?.name
  if (custom) return custom
  const info = roster.nodes?.find((n) => n.node_ip === nodeIp)
  return info?.hostname || undefined
}

function resolveSessionLabel(s: Session, roster: Roster | null, prefix: string): string {
  const custom = roster?.labels?.sessions?.[`${s.node_ip}/${s.name}`]?.name
  if (custom) return custom
  return s.generated_title || stripSessionPrefix(s.name, prefix)
}

export function reconcileSessionView(
  prevState: PaneState,
  view: V21SessionView,
  roster: Roster | null,
  opts?: ReconcileSessionViewOptions,
): ReconcileSessionViewResult {
  const windows = Array.isArray(view?.windows) ? view.windows : []
  if (!view || !view.session_id) {
    return { state: prevState, changed: false, matchedBlockIds: [], addedTerminalKeys: [] }
  }

  const applyFocus = opts?.applyFocus === true
  const viewport = opts?.viewport ?? { vw: 1280, vh: 800 }
  let localCounter = 1
  const alloc =
    opts?.allocateId ??
    ((prefix: string) => {
      const id = `${prefix}_v21_${localCounter++}`
      return id
    })

  const prefix = roster?.prefix || 'kore-'
  const selfIp =
    roster?.nodes?.find((n) => n.self)?.node_ip ||
    roster?.nodes?.[0]?.node_ip ||
    '127.0.0.1'

  // Index live roster sessions by entity_id (block_id), full name, and bare name.
  const rosterByKey = new Map<string, Session>()
  for (const s of roster?.sessions || []) {
    if (s.entity_id) rosterByKey.set(s.entity_id, s)
    rosterByKey.set(s.name, s)
    const bare = stripSessionPrefix(s.name, prefix)
    if (!rosterByKey.has(bare)) rosterByKey.set(bare, s)
  }

  // Index existing tabs & groups across ALL workspaces and floating panes for 100% zero-unmount reuse.
  const existingTabByBlockId = new Map<string, PaneTab>()
  const existingTermByName = new Map<string, TerminalPaneTab>()
  const existingGroupByTabId = new Map<string, string>()
  const workspaceByWindowId = new Map<string, Workspace>()
  const workspaceByBlockId = new Map<string, Workspace>()
  const existingFloatByLayerId = new Map<string, FloatingPaneItem>()
  const existingFloatByBlockId = new Map<string, FloatingPaneItem>()

  for (const wid of prevState.workspaceOrder) {
    const ws = prevState.workspaces[wid]
    if (!ws) continue
    const layout: WorkspaceLayout =
      wid === prevState.activeWorkspaceId
        ? {
            root: prevState.root,
            groups: prevState.groups,
            tabs: prevState.tabs,
            focusedGroupId: prevState.focusedGroupId,
            zoomedGroupId: prevState.zoomedGroupId,
          }
        : ws.layout
    if (ws.v21WindowId) {
      workspaceByWindowId.set(ws.v21WindowId, ws)
    }
    for (const [gid, g] of Object.entries(layout.groups)) {
      for (const tid of g.tabIds) {
        existingGroupByTabId.set(tid, gid)
      }
    }
    for (const tab of Object.values(layout.tabs)) {
      const bid = tabBlockId(tab)
      if (bid) {
        existingTabByBlockId.set(bid, tab)
        workspaceByBlockId.set(bid, ws)
      }
      if (tab.kind === 'terminal') {
        existingTermByName.set(tab.name, tab)
        const bare = stripSessionPrefix(tab.name, prefix)
        if (!existingTermByName.has(bare)) existingTermByName.set(bare, tab)
        workspaceByBlockId.set(tab.name, ws)
        if (!workspaceByBlockId.has(bare)) workspaceByBlockId.set(bare, ws)
      }
    }
  }

  for (const flt of prevState.floatingPanes) {
    if (flt.v21LayerId) existingFloatByLayerId.set(flt.v21LayerId, flt)
    const fltBid = tabBlockId(flt.tab)
    if (fltBid) {
      existingFloatByBlockId.set(fltBid, flt)
      if (!existingTabByBlockId.has(fltBid)) {
        existingTabByBlockId.set(fltBid, flt.tab)
      }
    }
    if (flt.tab.kind === 'terminal' && !existingTermByName.has(flt.tab.name)) {
      existingTermByName.set(flt.tab.name, flt.tab)
    }
  }

  const matchedBlockIds: string[] = []
  const addedTerminalKeys: string[] = []

  const buildTabForBlock = (block: V21BlockView, authoritative = true): PaneTab => {
    matchedBlockIds.push(block.block_id)
    const kind = classifyBlockKind(block)
    const hasExplicitConfig = authoritative || block.panel_config !== undefined
    const cfg = asRecord(block.panel_config)
    const existingByBlock = existingTabByBlockId.get(block.block_id)

    if (kind === 'browser') {
      const existingBrowser = existingByBlock?.kind === 'browser' ? existingByBlock : undefined
      const rawUrl = pickString(cfg, 'url')
      const url = hasExplicitConfig
        ? rawUrl
          ? normalizePanelUrl(rawUrl)
          : ''
        : existingBrowser?.url || ''
      const title = hasExplicitConfig
        ? pickString(cfg, 'title') ??
          (block.label && block.label.trim() ? block.label.trim() : undefined)
        : block.label && block.label.trim()
          ? block.label.trim()
          : existingBrowser?.title
      const tab: BrowserPaneTab = {
        id: existingBrowser?.id || alloc('t'),
        kind: 'browser',
        blockId: block.block_id,
        url,
        ...(title ? { title } : {}),
      }
      return tab
    }

    if (kind === 'files') {
      const existingFiles = existingByBlock?.kind === 'files' ? existingByBlock : undefined
      const cfgPath = pickString(cfg, 'path')
      const cfgRoot = pickString(cfg, 'root')
      const cfgSelected = pickString(cfg, 'selected_file', 'selectedFile')
      const nodeIp = pickString(cfg, 'node_ip', 'nodeIp') || existingFiles?.node_ip || selfIp
      const resolvedPath =
        cfgPath ||
        cfgRoot ||
        (cfgSelected ? parentDirOf(cfgSelected) : undefined) ||
        (hasExplicitConfig ? '/' : existingFiles?.path || '/')
      const resolvedRoot =
        cfgRoot ||
        cfgPath ||
        (cfgSelected ? parentDirOf(cfgSelected) : undefined) ||
        (hasExplicitConfig ? resolvedPath : existingFiles?.root || resolvedPath)
      const resolvedSelected = hasExplicitConfig ? cfgSelected : existingFiles?.selectedFile
      const nodeName =
        pickString(cfg, 'node_name', 'nodeName') ||
        existingFiles?.nodeName ||
        resolveNodeLabel(nodeIp, roster)
      const tab: FilesPaneTab = {
        id: existingFiles?.id || alloc('t'),
        kind: 'files',
        blockId: block.block_id,
        node_ip: nodeIp,
        root: resolvedRoot,
        path: resolvedPath,
        ...(nodeName ? { nodeName } : {}),
        ...(resolvedSelected ? { selectedFile: resolvedSelected } : {}),
      }
      return tab
    }

    // Terminal block (`kore.terminal.shell` / default)
    const bareId = stripSessionPrefix(block.block_id, prefix)
    const live = rosterByKey.get(block.block_id) || rosterByKey.get(bareId)
    const existingTerm =
      (existingByBlock?.kind === 'terminal' ? existingByBlock : undefined) ||
      (live ? existingTermByName.get(live.name) : undefined) ||
      existingTermByName.get(block.block_id) ||
      existingTermByName.get(bareId)

    const nodeIp = live?.node_ip || existingTerm?.node_ip || selfIp
    const name = live?.name || existingTerm?.name || block.block_id
    const sessKeyStr = `${nodeIp}/${name}`
    if (!existingTerm) {
      addedTerminalKeys.push(sessKeyStr)
    }
    const label = live
      ? resolveSessionLabel(live, roster, prefix)
      : block.label?.trim() || existingTerm?.label || bareId
    const node = resolveNodeLabel(nodeIp, roster) || existingTerm?.node
    const provider = live?.detected_provider || live?.provider || existingTerm?.provider || 'shell'
    const runtime = live?.runtime || existingTerm?.runtime || 'native-pty'
    const cwd = live?.live_cwd || live?.cwd || existingTerm?.cwd || '~'

    const tab: TerminalPaneTab = {
      ...(existingTerm ?? {}),
      id: existingTerm?.id || alloc('t'),
      kind: 'terminal',
      blockId: block.block_id,
      node_ip: nodeIp,
      name,
      writable: live ? live.writable : existingTerm ? existingTerm.writable : true,
      label,
      ...(node ? { node } : {}),
      provider,
      runtime,
      cwd,
    }
    return tab
  }

  const nextWorkspaces: Record<string, Workspace> = { ...prevState.workspaces }
  // Sync current active workspace layout into snapshot before mutating
  const prevActiveWs = nextWorkspaces[prevState.activeWorkspaceId]
  if (prevActiveWs) {
    nextWorkspaces[prevActiveWs.id] = {
      ...prevActiveWs,
      layout: {
        root: prevState.root,
        groups: prevState.groups,
        tabs: prevState.tabs,
        focusedGroupId: prevState.focusedGroupId,
        zoomedGroupId: prevState.zoomedGroupId,
      },
    }
  }

  const nextOrder = [...prevState.workspaceOrder]
  const claimedWsIds = new Set<string>()
  const claimedTabIds = new Set<string>()
  const claimedBlockIds = new Set<string>()
  const claimedFloatIds = new Set<string>()
  const windowIdToWsId = new Map<string, string>()
  const reconciledFloating: FloatingPaneItem[] = []
  const now = Date.now()

  const markTabClaimed = (tab: PaneTab) => {
    claimedTabIds.add(tab.id)
    const bid = tabBlockId(tab)
    if (bid) claimedBlockIds.add(bid)
  }

  for (const win of windows) {
    const layers = Array.isArray(win.layers) ? win.layers : []
    const tiledLayer = layers.find((l) => l.kind === 'tiled') ?? layers[0]
    const floatingLayers = layers.filter((l) => l !== tiledLayer && l.kind !== 'tiled')

    // Match an existing workspace for this window (1:1 by v21WindowId, else by shared block, else active placeholder)
    const tiledBlockIds = tiledLayer
      ? Array.from(
          new Set([
            ...(tiledLayer.blocks || []).map((b) => b.block_id),
            ...collectLayoutBlockIds(tiledLayer.layout),
          ]),
        )
      : []

    let targetWs: Workspace | undefined = workspaceByWindowId.get(win.window_id)
    if (targetWs && claimedWsIds.has(targetWs.id)) targetWs = undefined
    if (!targetWs) {
      for (const bid of tiledBlockIds) {
        const cand = workspaceByBlockId.get(bid)
        if (cand && !claimedWsIds.has(cand.id)) {
          targetWs = cand
          break
        }
      }
    }
    if (
      !targetWs &&
      windows.length === 1 &&
      prevActiveWs &&
      !claimedWsIds.has(prevActiveWs.id) &&
      (!prevActiveWs.v21WindowId || prevActiveWs.v21WindowId === win.window_id)
    ) {
      targetWs = prevActiveWs
    }

    const wsId = targetWs?.id || alloc('ws')
    claimedWsIds.add(wsId)
    windowIdToWsId.set(win.window_id, wsId)

    const prevWsLayout: WorkspaceLayout | null = targetWs
      ? targetWs.id === prevState.activeWorkspaceId
        ? {
            root: prevState.root,
            groups: prevState.groups,
            tabs: prevState.tabs,
            focusedGroupId: prevState.focusedGroupId,
            zoomedGroupId: prevState.zoomedGroupId,
          }
        : targetWs.layout
      : null

    // Build tiled split tree and tabs
    const blockMap = new Map<string, V21BlockView>()
    for (const b of tiledLayer?.blocks || []) {
      blockMap.set(b.block_id, b)
    }

    const nextGroups: Record<string, TabGroup> = {}
    const nextTabs: Record<string, PaneTab> = {}
    const blockToGroupId = new Map<string, string>()
    const usedGroupIds = new Set<string>()

    const allocGroupForTab = (tab: PaneTab): string => {
      const preferred = existingGroupByTabId.get(tab.id)
      const gid = preferred && !usedGroupIds.has(preferred) ? preferred : alloc('g')
      usedGroupIds.add(gid)
      nextTabs[tab.id] = tab
      nextGroups[gid] = { id: gid, tabIds: [tab.id], activeTabId: tab.id }
      const bid = tabBlockId(tab)
      if (bid) blockToGroupId.set(bid, gid)
      if (tab.kind === 'terminal') blockToGroupId.set(tab.name, gid)
      return gid
    }

    const buildSplitNode = (node: V21ViewLayoutNode): PaneSplitNode | null => {
      if (typeof node.block_id === 'string' && node.block_id) {
        const realBlk = blockMap.get(node.block_id)
        const blk = realBlk ?? { block_id: node.block_id }
        const tab = buildTabForBlock(blk, Boolean(realBlk))
        const gid = allocGroupForTab(tab)
        return { type: 'group', groupId: gid }
      }
      if (node.split) {
        const a = buildSplitNode(node.split.before)
        const b = buildSplitNode(node.split.after)
        if (a && b) {
          const dir: SplitDir = node.split.direction === 'vertical' ? 'col' : 'row'
          return {
            type: 'split',
            id: node.split.split_id || alloc('s'),
            dir,
            ratio: clampRatio(node.split.ratio),
            manualRatio: true,
            a,
            b,
          }
        }
        return a || b
      }
      return null
    }

    let nextRoot: PaneSplitNode | null = tiledLayer?.layout ? buildSplitNode(tiledLayer.layout) : null
    if (!nextRoot && tiledLayer?.blocks && tiledLayer.blocks.length > 0) {
      // Fallback: arrange listed blocks horizontally when layout tree is omitted
      for (const blk of tiledLayer.blocks) {
        const tab = buildTabForBlock(blk, true)
        const gid = allocGroupForTab(tab)
        const leaf: PaneSplitNode = { type: 'group', groupId: gid }
        nextRoot = nextRoot
          ? { type: 'split', id: alloc('s'), dir: 'row', ratio: 0.5, a: nextRoot, b: leaf }
          : leaf
      }
    }

    // Preserve any existing local client-only `browser` or `files` tabs (e.g. opened via `app.open` / `kore open`)
    // so subsequent `session_view_changed` reconciliations never wipe them out.
    if (prevWsLayout) {
      for (const prevGid of listGroupIds(prevWsLayout.root)) {
        const g = prevWsLayout.groups[prevGid]
        if (!g) continue
        for (const tid of g.tabIds) {
          const localTab = prevWsLayout.tabs[tid]
          if (
            !localTab ||
            (localTab.kind !== 'browser' && localTab.kind !== 'files') ||
            localTab.blockId
          ) {
            continue
          }
          if (nextTabs[localTab.id]) continue
          const gid = !usedGroupIds.has(prevGid) ? prevGid : alloc('g')
          usedGroupIds.add(gid)
          nextTabs[localTab.id] = localTab
          nextGroups[gid] = { id: gid, tabIds: [localTab.id], activeTabId: localTab.id }
          const leaf: PaneSplitNode = { type: 'group', groupId: gid }
          nextRoot = nextRoot
            ? { type: 'split', id: alloc('s'), dir: 'row', ratio: 0.5, a: nextRoot, b: leaf }
            : leaf
        }
      }
    }

    if (!nextRoot) {
      const emptyGid =
        prevWsLayout && prevWsLayout.focusedGroupId && !usedGroupIds.has(prevWsLayout.focusedGroupId)
          ? prevWsLayout.focusedGroupId
          : alloc('g')
      nextGroups[emptyGid] = { id: emptyGid, tabIds: [], activeTabId: null }
      nextRoot = { type: 'group', groupId: emptyGid }
    }

    const groupList = listGroupIds(nextRoot)
    const serverFocusedGid =
      (win.focused_block_id && blockToGroupId.get(win.focused_block_id)) || null
    const prevFocusedGid =
      prevWsLayout?.focusedGroupId && nextGroups[prevWsLayout.focusedGroupId]
        ? prevWsLayout.focusedGroupId
        : null

    const focusedGroupId = applyFocus
      ? serverFocusedGid || prevFocusedGid || groupList[0]
      : prevFocusedGid || serverFocusedGid || groupList[0]

    const serverZoomedBlock = win.zoomed_block_id || win.tiled_zoomed_block_id || null
    const serverZoomedGid = serverZoomedBlock ? blockToGroupId.get(serverZoomedBlock) || null : null
    const prevZoomedGid =
      prevWsLayout?.zoomedGroupId && nextGroups[prevWsLayout.zoomedGroupId]
        ? prevWsLayout.zoomedGroupId
        : null
    const prevServerZoomed =
      opts?.prevFocus?.windowZoomedBlocks &&
      win.window_id in opts.prevFocus.windowZoomedBlocks
        ? opts.prevFocus.windowZoomedBlocks[win.window_id]
        : opts?.prevFocus && opts.prevFocus.windowId === win.window_id
          ? opts.prevFocus.zoomedBlockId ?? null
          : undefined
    const serverZoomChanged =
      prevServerZoomed !== undefined && prevServerZoomed !== serverZoomedBlock

    const zoomedGroupId = normalizeZoom(
      nextRoot,
      !prevWsLayout || opts?.isBootstrap || applyFocus || serverZoomChanged
        ? serverZoomedGid
        : prevZoomedGid,
    )

    const firstMetaTab = Object.values(nextTabs).find(
      (t) => t.kind === 'terminal' || t.kind === 'files',
    )
    const wsNodeIp =
      (firstMetaTab && 'node_ip' in firstMetaTab ? firstMetaTab.node_ip : undefined) ||
      targetWs?.node_ip ||
      selfIp
    const wsCwd =
      (firstMetaTab?.kind === 'terminal' ? firstMetaTab.cwd : firstMetaTab?.kind === 'files' ? firstMetaTab.path : undefined) ||
      targetWs?.cwd ||
      '~'

    const nextWs: Workspace = {
      id: wsId,
      title: win.label?.trim() ? win.label.trim() : targetWs?.title,
      v21SessionId: view.session_id,
      v21WindowId: win.window_id,
      node_ip: wsNodeIp,
      cwd: wsCwd,
      pinned: targetWs?.pinned,
      layout: {
        root: nextRoot,
        groups: nextGroups,
        tabs: nextTabs,
        focusedGroupId,
        zoomedGroupId,
      },
      createdAt: targetWs?.createdAt ?? now,
      updatedAt: now,
    }
    nextWorkspaces[wsId] = nextWs
    for (const tab of Object.values(nextTabs)) {
      markTabClaimed(tab)
    }
    if (!nextOrder.includes(wsId)) {
      nextOrder.push(wsId)
    }

    // Reconcile floating layers for this window
    for (const flayer of floatingLayers) {
      const hasRealFloatBlocks = Boolean(flayer.blocks && flayer.blocks.length > 0)
      const fBlocks = hasRealFloatBlocks
        ? flayer.blocks!
        : collectLayoutBlockIds(flayer.layout).map((bid) => ({ block_id: bid }))
      for (const fblk of fBlocks) {
        const tab = buildTabForBlock(fblk, hasRealFloatBlocks)
        markTabClaimed(tab)
        const byBlock = existingFloatByBlockId.get(fblk.block_id)
        const byLayer = fBlocks.length === 1 ? existingFloatByLayerId.get(flayer.layer_id) : undefined
        const existingFlt =
          byBlock && !claimedFloatIds.has(byBlock.id)
            ? byBlock
            : byLayer && !claimedFloatIds.has(byLayer.id)
              ? byLayer
              : undefined
        const fltId = existingFlt?.id || alloc('flt')
        claimedFloatIds.add(fltId)
        const px = clampFloatPx(flayer.bounds, viewport, reconciledFloating.length)
        reconciledFloating.push({
          id: fltId,
          tab,
          v21LayerId: flayer.layer_id,
          v21SessionId: view.session_id,
          ...px,
          minimized: flayer.state === 'minimized',
          corner: existingFlt?.corner || 'bottom-right',
          zIndex: existingFlt?.zIndex ?? FLOAT_Z_MIN + reconciledFloating.length,
        })
      }
    }
  }

  // Drop workspaces previously owned by THIS session_id whose v21WindowId disappeared from `view.windows`,
  // and prune unclaimed non-v21 duplicate workspaces whose non-empty tabs are all already covered by
  // reconciled workspaces or floating panes (e.g. startup / `kore split` race before v21SessionId stamp).
  const finalOrder: string[] = []
  let removedWorkspaceCount = 0
  for (const wid of nextOrder) {
    const ws = nextWorkspaces[wid]
    if (!ws) continue
    if (ws.v21SessionId === view.session_id && !claimedWsIds.has(wid)) {
      delete nextWorkspaces[wid]
      removedWorkspaceCount += 1
      continue
    }
    if (!ws.v21SessionId && !claimedWsIds.has(wid)) {
      const wsTabs = Object.values(ws.layout.tabs)
      if (
        wsTabs.length > 0 &&
        wsTabs.every((t) => {
          if (claimedTabIds.has(t.id)) return true
          const bid = tabBlockId(t)
          return Boolean(bid && claimedBlockIds.has(bid))
        })
      ) {
        delete nextWorkspaces[wid]
        removedWorkspaceCount += 1
        continue
      }
    }
    finalOrder.push(wid)
  }

  // Preserve non-v21 / other-session floating panes and append reconciled ones for this session
  const preservedFloating = prevState.floatingPanes.filter(
    (f) => f.v21SessionId !== view.session_id,
  )
  const removedFloatingCount = prevState.floatingPanes.length - preservedFloating.length

  if (windows.length === 0 && removedWorkspaceCount === 0 && removedFloatingCount === 0) {
    return { state: prevState, changed: false, matchedBlockIds: [], addedTerminalKeys: [] }
  }

  // Ensure PaneState always retains at least one workspace if all workspaces were removed
  if (finalOrder.length === 0) {
    const emptyGid = alloc('g')
    const emptyWsId = alloc('ws')
    nextWorkspaces[emptyWsId] = {
      id: emptyWsId,
      node_ip: selfIp,
      cwd: '~',
      layout: {
        root: { type: 'group', groupId: emptyGid },
        groups: { [emptyGid]: { id: emptyGid, tabIds: [], activeTabId: null } },
        tabs: {},
        focusedGroupId: emptyGid,
        zoomedGroupId: null,
      },
      createdAt: now,
      updatedAt: now,
    }
    finalOrder.push(emptyWsId)
  }

  const mergedFloating = normalizeZIndexes([...preservedFloating, ...reconciledFloating])

  // Active workspace & mainMode focus invariant:
  // When `applyFocus === false`, NEVER switch activeWorkspaceId or mainMode (unless active workspace was removed).
  const serverActiveWsId =
    (view.active_window_id && windowIdToWsId.get(view.active_window_id)) ||
    (windows[0] ? windowIdToWsId.get(windows[0].window_id) : undefined) ||
    finalOrder[0]
  const nextActiveWsId =
    applyFocus && serverActiveWsId && nextWorkspaces[serverActiveWsId]
      ? serverActiveWsId
      : nextWorkspaces[prevState.activeWorkspaceId]
        ? prevState.activeWorkspaceId
        : serverActiveWsId || finalOrder[0]

  const activeWs = nextWorkspaces[nextActiveWsId]
  const nextMainMode = applyFocus ? 'workbench' : prevState.mainMode

  const addedKeySet = new Set(addedTerminalKeys)
  const nextDismissed =
    addedKeySet.size > 0
      ? prevState.dismissedSessions.filter((k) => !addedKeySet.has(k))
      : prevState.dismissedSessions

  const nextState: PaneState = {
    ...prevState,
    ...(activeWs ? activeWs.layout : {}),
    workspaces: nextWorkspaces,
    workspaceOrder: finalOrder,
    activeWorkspaceId: nextActiveWsId,
    dismissedSessions: nextDismissed,
    mainMode: nextMainMode,
    floatingPanes: mergedFloating,
  }

  return {
    state: nextState,
    changed: true,
    matchedBlockIds,
    addedTerminalKeys,
  }
}

export function removeSessionFromPaneState(
  prevState: PaneState,
  sessionId: string,
  opts?: Omit<ReconcileSessionViewOptions, 'applyFocus'>,
): ReconcileSessionViewResult {
  if (!sessionId) {
    return { state: prevState, changed: false, matchedBlockIds: [], addedTerminalKeys: [] }
  }
  return reconcileSessionView(
    prevState,
    { revision: 0, session_id: sessionId, windows: [] },
    null,
    { ...opts, applyFocus: false },
  )
}

/**
 * Identify previously-known v2.1 session IDs that exist in PaneState (workspaces or floatingPanes)
 * or runtime revision tracking, yet are absent from the authoritative live session set on bootstrap.
 */
export function collectStaleSessionIds(
  paneState: Pick<PaneState, 'workspaces' | 'floatingPanes'>,
  liveSessionIds: ReadonlySet<string>,
  trackedSessionIds?: Iterable<string>,
): string[] {
  const stale = new Set<string>()
  for (const ws of Object.values(paneState.workspaces)) {
    if (ws.v21SessionId && !liveSessionIds.has(ws.v21SessionId)) {
      stale.add(ws.v21SessionId)
    }
  }
  for (const flt of paneState.floatingPanes) {
    if (flt.v21SessionId && !liveSessionIds.has(flt.v21SessionId)) {
      stale.add(flt.v21SessionId)
    }
  }
  if (trackedSessionIds) {
    for (const sid of trackedSessionIds) {
      if (sid && !liveSessionIds.has(sid)) {
        stale.add(sid)
      }
    }
  }
  return Array.from(stale)
}

/**
 * Match a terminal tab against a session descriptor by `(node_ip, name)` or `blockId` fallback
 * (converging `openSession` dedup across both floating panes and tiled workspaces).
 */
export function matchesTerminalSession(
  tab: PaneTab,
  session: { node_ip: string; name: string; blockId?: string },
): tab is TerminalPaneTab {
  if (tab.kind !== 'terminal') return false
  if (tab.node_ip === session.node_ip && tab.name === session.name) return true
  return Boolean(session.blockId && tab.blockId && tab.blockId === session.blockId)
}

export type TerminalSessionMatch =
  | { kind: 'floating'; floatingId: string; tabId: string; tab: TerminalPaneTab }
  | { kind: 'workspace'; workspaceId: string; groupId: string; tabId: string; tab: TerminalPaneTab }

export function findTerminalSessionMatch(
  s: PaneState,
  session: { node_ip: string; name: string; blockId?: string },
): TerminalSessionMatch | null {
  for (const flt of s.floatingPanes) {
    if (matchesTerminalSession(flt.tab, session)) {
      return {
        kind: 'floating',
        floatingId: flt.id,
        tabId: flt.tab.id,
        tab: flt.tab,
      }
    }
  }
  const order = [s.activeWorkspaceId, ...s.workspaceOrder.filter((id) => id !== s.activeWorkspaceId)]
  for (const wid of order) {
    const ws = s.workspaces[wid]
    if (!ws) continue
    const layout = wid === s.activeWorkspaceId ? s : ws.layout
    for (const gid of listGroupIds(layout.root)) {
      const g = layout.groups[gid]
      if (!g) continue
      for (const tid of g.tabIds) {
        const t = layout.tabs[tid]
        if (t && matchesTerminalSession(t, session)) {
          return {
            kind: 'workspace',
            workspaceId: wid,
            groupId: gid,
            tabId: tid,
            tab: t,
          }
        }
      }
    }
  }
  return null
}

// ---------------------------------------------------------------------------
// In-Place Block Config Patch (`block_config_changed` — Zero Remount, Zero Focus Steal)
// ---------------------------------------------------------------------------

function patchTabWithConfig(
  tab: PaneTab,
  panelConfig: Record<string, unknown> | null | undefined,
): PaneTab {
  if (panelConfig === undefined) return tab
  const cfg = panelConfig === null ? {} : asRecord(panelConfig)
  if (!cfg) return tab

  if (tab.kind === 'browser') {
    const rawUrl = typeof cfg.url === 'string' ? cfg.url.trim() : ''
    const nextUrl = rawUrl ? normalizePanelUrl(rawUrl) : ''
    const nextTitle =
      typeof cfg.title === 'string' && cfg.title.trim() ? cfg.title.trim() : undefined
    if (nextUrl === tab.url && nextTitle === tab.title) return tab
    return {
      ...tab,
      url: nextUrl,
      ...(nextTitle !== undefined ? { title: nextTitle } : { title: undefined }),
    }
  }

  if (tab.kind === 'files') {
    const nextNodeIp = pickString(cfg, 'node_ip', 'nodeIp') || tab.node_ip
    const cfgPath = pickString(cfg, 'path')
    const cfgRoot = pickString(cfg, 'root')
    const nextSelected = pickString(cfg, 'selected_file', 'selectedFile')
    const nextPath =
      cfgPath ||
      cfgRoot ||
      (nextSelected ? parentDirOf(nextSelected) : undefined) ||
      '/'
    const nextRoot =
      cfgRoot ||
      cfgPath ||
      (nextSelected ? parentDirOf(nextSelected) : undefined) ||
      nextPath

    if (
      nextPath === tab.path &&
      nextRoot === tab.root &&
      nextSelected === tab.selectedFile &&
      nextNodeIp === tab.node_ip
    ) {
      return tab
    }
    return {
      ...tab,
      node_ip: nextNodeIp,
      root: nextRoot,
      path: nextPath,
      selectedFile: nextSelected,
    }
  }

  return tab
}

export function patchBlockConfig(
  prevState: PaneState,
  blockId: string,
  panelConfig: Record<string, unknown> | null | undefined,
): { state: PaneState; changed: boolean } {
  if (!blockId || (panelConfig !== null && !asRecord(panelConfig))) {
    return { state: prevState, changed: false }
  }

  let changed = false

  // 1. Patch active top-level tabs
  let nextTopTabs = prevState.tabs
  for (const [tid, tab] of Object.entries(prevState.tabs)) {
    if (tabBlockId(tab) !== blockId) continue
    const patched = patchTabWithConfig(tab, panelConfig)
    if (patched !== tab) {
      if (nextTopTabs === prevState.tabs) nextTopTabs = { ...prevState.tabs }
      nextTopTabs[tid] = patched
      changed = true
    }
  }

  // 2. Patch all workspaces (keeping active workspace in sync)
  let nextWorkspaces = prevState.workspaces
  for (const [wid, ws] of Object.entries(prevState.workspaces)) {
    const wsTabs = wid === prevState.activeWorkspaceId ? nextTopTabs : ws.layout.tabs
    let patchedWsTabs = wsTabs
    let wsChanged = wid === prevState.activeWorkspaceId && nextTopTabs !== prevState.tabs
    if (wid !== prevState.activeWorkspaceId) {
      for (const [tid, tab] of Object.entries(ws.layout.tabs)) {
        if (tabBlockId(tab) !== blockId) continue
        const patched = patchTabWithConfig(tab, panelConfig)
        if (patched !== tab) {
          if (patchedWsTabs === ws.layout.tabs) patchedWsTabs = { ...ws.layout.tabs }
          patchedWsTabs[tid] = patched
          wsChanged = true
          changed = true
        }
      }
    }
    if (wsChanged) {
      if (nextWorkspaces === prevState.workspaces) nextWorkspaces = { ...prevState.workspaces }
      nextWorkspaces[wid] = {
        ...ws,
        layout: {
          ...ws.layout,
          tabs: patchedWsTabs,
        },
      }
    }
  }

  // 3. Patch floating panes
  let nextFloating = prevState.floatingPanes
  for (let i = 0; i < prevState.floatingPanes.length; i++) {
    const flt = prevState.floatingPanes[i]
    if (tabBlockId(flt.tab) !== blockId) continue
    const patched = patchTabWithConfig(flt.tab, panelConfig)
    if (patched !== flt.tab) {
      if (nextFloating === prevState.floatingPanes) nextFloating = [...prevState.floatingPanes]
      nextFloating[i] = { ...flt, tab: patched }
      changed = true
    }
  }

  if (!changed) {
    return { state: prevState, changed: false }
  }

  // Strictly preserve focusedGroupId, zoomedGroupId, activeWorkspaceId, mainMode
  return {
    changed: true,
    state: {
      ...prevState,
      tabs: nextTopTabs,
      workspaces: nextWorkspaces,
      floatingPanes: nextFloating,
    },
  }
}

// ---------------------------------------------------------------------------
// v2.1 WS Event Parsing, `client.reply` Framing, and `app.open` Arg Parsing
// ---------------------------------------------------------------------------

const DESTRUCTIVE_ACTION_RE =
  /destroy|delete|kill|remove|prune|terminate|close|force|danger|destructive/i

function normalizePromptDetails(raw: unknown): string | undefined {
  if (raw === undefined || raw === null) return undefined
  if (typeof raw === 'string') {
    const trimmed = raw.trim()
    return trimmed.length > 0 ? trimmed : undefined
  }
  try {
    return JSON.stringify(raw, null, 2)
  } catch {
    return String(raw)
  }
}

export function normalizeClientPromptRequest(
  callId: string,
  rawPayload: Record<string, unknown> | null | undefined,
  opts?: { sessionId?: string; timeoutMs?: number; now?: number },
): V21ClientPromptRequest {
  const base = asRecord(rawPayload) ?? {}
  const promptObj = asRecord(base.prompt)
  const merged: Record<string, unknown> = {
    ...base,
    ...(promptObj ?? {}),
  }

  const title = pickString(merged, 'title') || '确认操作'
  const message = pickString(merged, 'message', 'description', 'body') || ''
  let kind = pickString(merged, 'kind', 'mode')
  if (!kind) {
    const actionHint = pickString(merged, 'action', 'operation', 'intent')
    if (merged.confirm_token || (actionHint && DESTRUCTIVE_ACTION_RE.test(actionHint))) {
      kind = 'destructive'
    }
  }
  const details = normalizePromptDetails(merged.details)
  const options = normalizePromptOptions(merged.options)
  const sessionId =
    opts?.sessionId || pickString(merged, 'session_id', 'sessionId', 'session')
  const blocks = pickStringArray(merged, 'affected_blocks', 'blocks', 'block_ids')
  const agents = pickStringArray(
    merged,
    'active_agents',
    'agents',
    'agent_names',
    'affected_agents',
  )
  const timeoutMs =
    typeof merged.timeout_ms === 'number' && merged.timeout_ms > 0
      ? merged.timeout_ms
      : typeof opts?.timeoutMs === 'number' && opts.timeoutMs > 0
        ? opts.timeoutMs
        : typeof merged.timeout_s === 'number' && merged.timeout_s > 0
          ? merged.timeout_s * 1000
          : undefined
  const deadlineAt =
    typeof merged.deadlineAt === 'number' && Number.isFinite(merged.deadlineAt)
      ? merged.deadlineAt
      : typeof opts?.now === 'number' && Number.isFinite(opts.now)
        ? opts.now + (timeoutMs ?? 28_000)
        : undefined

  return {
    call_id: callId,
    title,
    message,
    ...(kind ? { kind } : {}),
    ...(details !== undefined ? { details } : {}),
    ...(options ? { options } : {}),
    ...(sessionId ? { session_id: sessionId } : {}),
    ...(blocks ? { blocks } : {}),
    ...(agents ? { agents } : {}),
    ...(timeoutMs ? { timeout_ms: timeoutMs } : {}),
    ...(deadlineAt !== undefined ? { deadlineAt } : {}),
    raw: merged,
  }
}

export function parseV21EventFrame(frame: Record<string, unknown>): ParsedV21Event | null {
  if (!frame || frame.t !== 'event') return null
  const outer = asRecord(frame.payload)
  if (!outer || typeof outer.type !== 'string') return null
  const outerType = outer.type
  const inner = asRecord(outer.payload)

  if (outerType === 'client_perform_requested') {
    const callId = pickString(inner, 'call_id')
    const action = pickString(inner, 'action')
    if (!callId || !action) return null
    return {
      kind: 'client_perform_requested',
      data: {
        call_id: callId,
        action,
        args: asRecord(inner?.args) ?? {},
        origin: pickString(inner, 'origin'),
        session_id: pickString(inner, 'session_id'),
        block_id: pickString(inner, 'block_id'),
        requested_by: pickString(inner, 'requested_by'),
        timeout_ms: typeof inner?.timeout_ms === 'number' ? inner.timeout_ms : undefined,
      },
    }
  }

  if (outerType === 'client_prompt_requested') {
    const callId = pickString(inner, 'call_id')
    if (!callId) return null
    return {
      kind: 'client_prompt_requested',
      data: normalizeClientPromptRequest(callId, inner),
    }
  }

  if (outerType === 'client_prompt_ended') {
    const callId = pickString(inner, 'call_id')
    if (!callId) return null
    return {
      kind: 'client_prompt_ended',
      data: {
        call_id: callId,
        reason: pickString(inner, 'reason') || 'ended',
      },
    }
  }

  if (outerType === 'session_created') {
    const sessionObj = asRecord(inner?.session)
    const sessionId =
      pickString(sessionObj, 'session_id', 'sessionId', 'id') ||
      pickString(inner, 'session_id', 'sessionId', 'id')
    if (!sessionId) return null
    return {
      kind: 'session_created',
      session_id: sessionId,
    }
  }

  if (outerType === 'session_destroyed') {
    const sessionId = pickString(inner, 'session_id', 'sessionId', 'id')
    if (!sessionId) return null
    return {
      kind: 'session_destroyed',
      session_id: sessionId,
    }
  }

  if (outerType === 'session_event') {
    const sessionId = pickString(inner, 'session_id')
    const ev = asRecord(inner?.event)
    const eventType = typeof ev?.type === 'string' ? ev.type : ''
    if (!sessionId || !eventType) return null
    if (eventType === 'session_destroyed') {
      return {
        kind: 'session_destroyed',
        session_id: sessionId,
      }
    }
    return {
      kind: 'session_event',
      sessionId,
      eventType,
      eventPayload: asRecord(ev?.payload) ?? {},
    }
  }

  return {
    kind: 'other',
    outerType,
    payload: outer.payload,
  }
}

export function buildClientReplyFrame(
  reqId: string,
  callId: string,
  outcome:
    | { ok: true; result?: unknown }
    | { ok: false; code?: string; message: string },
): V21ClientReplyFrame {
  if (outcome.ok) {
    return {
      t: 'request',
      id: reqId,
      method: 'client.reply',
      payload: {
        call_id: callId,
        result: outcome.result === undefined ? { ok: true } : outcome.result,
      },
    }
  }
  return {
    t: 'request',
    id: reqId,
    method: 'client.reply',
    payload: {
      call_id: callId,
      error: {
        code: outcome.code || 'internal',
        message: outcome.message || 'client action failed',
      },
    },
  }
}

function decodeFileUri(rawUrl: string): string {
  let decoded = rawUrl.slice('file://'.length)
  try {
    decoded = decodeURIComponent(decoded)
  } catch {
    /* keep raw decoded slice */
  }
  return decoded
}

function cleanFsPath(p: string): string {
  return p === '/' ? '/' : p.replace(/\/+$/, '')
}

export function parseAppOpenArgs(
  rawArgs: Record<string, unknown> | null | undefined,
  selfNodeIp: string,
): ParsedAppOpenTarget {
  const args = asRecord(rawArgs) ?? {}
  const rawSplit = typeof args.split === 'string' ? args.split.trim().toLowerCase() : ''
  const split: SplitDirection4 = VALID_SPLIT4.has(rawSplit as SplitDirection4)
    ? (rawSplit as SplitDirection4)
    : 'right'
  // Agent/CLI opens default to non-focus-stealing (`focus: false`) unless explicitly `focus: true`
  const focus = args.focus === true
  const external = args.external === true

  const rawUrl = pickString(args, 'url', 'target')
  const rawPath = pickString(args, 'path')
  const rawRoot = pickString(args, 'root')
  const explicitSelectedFile = pickString(args, 'selected_file', 'selectedFile')
  const nodeIp = pickString(args, 'node_ip', 'nodeIp') || selfNodeIp || '127.0.0.1'

  // 1. Explicit http(s) URL
  if (rawUrl && /^https?:\/\//i.test(rawUrl)) {
    const safeUrl = normalizePanelUrl(rawUrl)
    if (!safeUrl) return { kind: 'invalid', message: `Invalid HTTP URL: ${rawUrl}` }
    if (external) return { kind: 'external', url: safeUrl }
    return { kind: 'browser', url: safeUrl, split, focus }
  }

  const decodedFileUrl =
    rawUrl && /^file:\/\//i.test(rawUrl) ? decodeFileUri(rawUrl) : undefined
  const candidateFsPath =
    rawPath ||
    decodedFileUrl ||
    (rawUrl && (rawUrl.startsWith('/') || rawUrl.startsWith('~')) ? rawUrl : undefined)

  // 2. Explicit filesystem hints (`is_dir`, `selected_file`, `is_file`, `path`) ALWAYS take precedence
  //    over filename-extension heuristics so dot-containing directories like `/workspace/kore-v0.8.2`
  //    are never misclassified as files.
  if (args.is_dir === true && candidateFsPath) {
    const cleaned = cleanFsPath(candidateFsPath)
    return {
      kind: 'files',
      node_ip: nodeIp,
      root: rawRoot || cleaned,
      path: cleaned,
      split,
      focus,
    }
  }

  if (explicitSelectedFile) {
    const cleanedSel = cleanFsPath(explicitSelectedFile)
    const dir = rawPath ? cleanFsPath(rawPath) : parentDirOf(cleanedSel)
    return {
      kind: 'files',
      node_ip: nodeIp,
      root: rawRoot || dir,
      path: dir,
      selectedFile: cleanedSel,
      split,
      focus,
    }
  }

  if (args.is_file === true && candidateFsPath) {
    const cleaned = cleanFsPath(candidateFsPath)
    const dir = parentDirOf(cleaned)
    return {
      kind: 'files',
      node_ip: nodeIp,
      root: rawRoot || dir,
      path: dir,
      selectedFile: cleaned,
      split,
      focus,
    }
  }

  if (rawPath) {
    const cleaned = cleanFsPath(rawPath)
    return {
      kind: 'files',
      node_ip: nodeIp,
      root: rawRoot || cleaned,
      path: cleaned,
      split,
      focus,
    }
  }

  // 3. `file://...` URI fallback (heuristic only when no explicit hint was supplied)
  if (rawUrl && /^file:\/\//i.test(rawUrl)) {
    const decoded = decodedFileUrl ?? ''
    if (!decoded) return { kind: 'invalid', message: `Invalid file URL: ${rawUrl}` }
    const isDir = decoded === '/' || decoded.endsWith('/')
    const cleaned = cleanFsPath(decoded)
    if (!isDir && looksLikeFilePath(cleaned)) {
      const dir = parentDirOf(cleaned)
      return {
        kind: 'files',
        node_ip: nodeIp,
        root: rawRoot || dir,
        path: dir,
        selectedFile: cleaned,
        split,
        focus,
      }
    }
    return {
      kind: 'files',
      node_ip: nodeIp,
      root: rawRoot || cleaned,
      path: cleaned,
      split,
      focus,
    }
  }

  if (rawUrl) {
    // Bare filesystem path (e.g. `/workspace/project` or `~/notes.md`)
    if (rawUrl.startsWith('/') || rawUrl.startsWith('~')) {
      const isDir = rawUrl === '/' || rawUrl.endsWith('/')
      const cleaned = cleanFsPath(rawUrl)
      if (!isDir && looksLikeFilePath(cleaned)) {
        const dir = parentDirOf(cleaned)
        return {
          kind: 'files',
          node_ip: nodeIp,
          root: rawRoot || dir,
          path: dir,
          selectedFile: cleaned,
          split,
          focus,
        }
      }
      return {
        kind: 'files',
        node_ip: nodeIp,
        root: rawRoot || cleaned,
        path: cleaned,
        split,
        focus,
      }
    }
    // Port or bare host (e.g. "5173" or "localhost:8080")
    const safeUrl = normalizePanelUrl(rawUrl)
    if (safeUrl) {
      if (external) return { kind: 'external', url: safeUrl }
      return { kind: 'browser', url: safeUrl, split, focus }
    }
  }

  return { kind: 'invalid', message: 'app.open requires a valid url or path argument' }
}
