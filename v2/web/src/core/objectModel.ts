// Pure Client-Side v2.1 Object Model Store & Terminal Metadata Projection.
// Hierarchy: Session -> Window -> Layer (tiled + floating) -> Pane -> Block + FocusHistory + UndoClose.

import {
  BROWSER_CREATOR,
  CUSTOM_PANEL_CREATOR,
  FILE_CREATOR,
  FULL_RECT,
  TERMINAL_CREATOR,
  canonicalPanelFlavor,
  isTerminalCreator,
  resolvePanelKind,
  type BlockEventPayload,
  type BlockListing,
  type BlockView,
  type BootstrapResponse,
  type ControlEvent,
  type DesktopNotificationPayload,
  type HostEntry,
  type LastExitPayload,
  type LayerView,
  type PanelConfig,
  type PanelFlavorInput,
  type PanelKind,
  type ProgramStatusRecord,
  type ProgramStatusStateKind,
  type ProgressReportPayload,
  type Rect,
  type SemanticPromptPayload,
  type ServerStatus,
  type SessionSummary,
  type SessionView,
  type SplitDirection,
  type ViewLayoutNode,
  type WindowView,
} from './protocol.ts'

export interface FocusPlace {
  sessionId: string
  windowId: string
  blockId: string
}

export interface UndoCloseBanner {
  kind: 'block' | 'window' | 'session'
  label: string
  sessionId: string
  createdAt: number
  expiresAt: number
}

export interface BlockRuntimeMeta {
  blockId: string
  title?: string
  pwd?: string
  dormant?: boolean
  unread: boolean
  lastExit?: LastExitPayload | null
  /** OSC 7501 records keyed by record id (`""` for root). */
  programStatuses: Record<string, ProgramStatusRecord>
  /** Derived highest-priority state across all OSC 7501 records. */
  activityState: ProgramStatusStateKind
  /** Highest-priority OSC 7501 record (if any). */
  primaryStatus: ProgramStatusRecord | null
  /** OSC 133 semantic prompt state. */
  semanticPrompt?: {
    phase: string
    promptKind?: string
    exitCode?: number
    command?: string
    updatedAt: number
  }
  /** OSC 9;4 progress bar state. */
  progress?: {
    state: string
    progress: number | null
    updatedAt: number
  } | null
  /** OSC 7577 program resume records. */
  programResume?: {
    records: Array<Record<string, unknown>>
    reason: string
    updatedAt: number
  } | null
  /** Terminal bell (`\x07`) counter & latest timestamp. */
  bellCount?: number
  lastBellAt?: number
  lastNotification?: {
    title: string
    body: string
    at: number
  }
}

export interface ObjectModelState {
  clientId: string | null
  serverStatus: ServerStatus | null
  sessions: SessionSummary[]
  views: Record<string, SessionView>
  blocksBySession: Record<string, Record<string, BlockListing>>
  hosts: HostEntry[]
  hostReachability: Record<string, boolean>
  activeSessionId: string | null
  focusHistory: FocusPlace[]
  focusForwardStack: FocusPlace[]
  focusHistoryCursor: number | null
  undoCloseBanner: UndoCloseBanner | null
  blockMeta: Record<string, BlockRuntimeMeta>
}

export interface ActivityGroupItem {
  sessionId: string
  sessionLabel: string
  windowId: string | null
  windowLabel: string
  blockId: string
  blockLabel: string
  state: ProgramStatusStateKind
  record: ProgramStatusRecord | null
  unread: boolean
  progress: number | null
  progressState?: string | null
  lastBellAt?: number
  exitCode?: number
  updatedAt: number
}

const STATE_PRIORITY: Record<ProgramStatusStateKind, number> = {
  blocked: 4,
  error: 3,
  working: 2,
  done: 1,
  idle: 0,
}

export function createEmptyObjectModel(): ObjectModelState {
  return {
    clientId: null,
    serverStatus: null,
    sessions: [],
    views: {},
    blocksBySession: {},
    hosts: [],
    hostReachability: {},
    activeSessionId: null,
    focusHistory: [],
    focusForwardStack: [],
    focusHistoryCursor: null,
    undoCloseBanner: null,
    blockMeta: {},
  }
}

export function normalizeProgramState(raw?: string | null): ProgramStatusStateKind {
  switch ((raw || '').toLowerCase()) {
    case 'blocked':
      return 'blocked'
    case 'error':
      return 'error'
    case 'working':
      return 'working'
    case 'done':
      return 'done'
    default:
      return 'idle'
  }
}

function parseTimestampMs(raw?: string | number): number {
  if (typeof raw === 'number' && Number.isFinite(raw)) {
    return raw > 1e12 ? raw : raw * 1000
  }
  if (typeof raw === 'string' && raw.trim()) {
    const parsed = Date.parse(raw)
    if (!Number.isNaN(parsed)) return parsed
  }
  return Date.now()
}

function emptyBlockMeta(blockId: string): BlockRuntimeMeta {
  return {
    blockId,
    unread: false,
    programStatuses: {},
    activityState: 'idle',
    primaryStatus: null,
  }
}

function recomputeProgramStatus(records: Record<string, ProgramStatusRecord>): {
  activityState: ProgramStatusStateKind
  primaryStatus: ProgramStatusRecord | null
} {
  let bestState: ProgramStatusStateKind = 'idle'
  let bestPrio = 0
  let bestRec: ProgramStatusRecord | null = null
  let bestTs = -1

  for (const rec of Object.values(records)) {
    const st = normalizeProgramState(rec.state)
    const prio = STATE_PRIORITY[st]
    const ts = parseTimestampMs(rec.updated_at)
    if (prio > bestPrio || (prio === bestPrio && prio > 0 && ts >= bestTs)) {
      bestPrio = prio
      bestState = st
      bestRec = rec
      bestTs = ts
    }
  }
  return { activityState: bestState, primaryStatus: bestRec }
}

function applyProgramStatusRecord(
  prev: BlockRuntimeMeta,
  id: string,
  record: ProgramStatusRecord,
  isFocused: boolean,
): BlockRuntimeMeta {
  const nextStatuses = { ...prev.programStatuses }
  const rawState = (record.state || '').toLowerCase()
  if (rawState === 'clear') {
    const prefix = id ? `${id}/` : ''
    for (const k of Object.keys(nextStatuses)) {
      if (!id || k === id || k.startsWith(prefix)) delete nextStatuses[k]
    }
  } else {
    nextStatuses[id] = {
      ...record,
      id: id || record.id,
      state: normalizeProgramState(record.state),
      msg: record.msg ?? record.message,
    }
  }
  const { activityState, primaryStatus } = recomputeProgramStatus(nextStatuses)
  const shouldUnread =
    !isFocused && (activityState === 'blocked' || activityState === 'error' || activityState === 'done')
  return {
    ...prev,
    programStatuses: nextStatuses,
    activityState,
    primaryStatus,
    unread: prev.unread || shouldUnread,
  }
}

function removeProgramStatusIds(prev: BlockRuntimeMeta, ids: string[]): BlockRuntimeMeta {
  if (ids.length === 0) return prev
  const nextStatuses = { ...prev.programStatuses }
  let changed = false
  for (const id of ids) {
    if (id in nextStatuses) {
      delete nextStatuses[id]
      changed = true
    }
  }
  if (!changed) return prev
  const { activityState, primaryStatus } = recomputeProgramStatus(nextStatuses)
  return { ...prev, programStatuses: nextStatuses, activityState, primaryStatus }
}

export function normalizeBlockHost(
  rawHost: string | undefined | null,
  model: Pick<ObjectModelState, 'hosts' | 'serverStatus'>,
  rosterNodes?: Array<{ node_ip: string; self?: boolean; hostname?: string }>,
): string | undefined {
  const q = (rawHost || '').trim()
  if (!q) return undefined
  const lower = q.toLowerCase()
  if (lower === 'local' || lower === 'localhost' || lower === '127.0.0.1' || lower === '::1') {
    return undefined
  }
  if (
    (model.serverStatus?.host_id && q === model.serverStatus.host_id) ||
    (model.serverStatus?.node_id && q === model.serverStatus.node_id)
  ) {
    return undefined
  }
  const matchedRoster = rosterNodes?.find((n) => n.node_ip === q || n.hostname === q)
  if (matchedRoster?.self) return undefined

  const matchedHost = model.hosts.find((h) => {
    if (h.node_id && h.node_id === q) return true
    if (h.host_id && h.host_id === q) return true
    if (h.id && h.id === q) return true
    if (h.label && h.label.toLowerCase() === lower) return true
    return (h.endpoints ?? []).some((ep) => {
      if (ep === q) return true
      try {
        const normalized = /^[a-z][a-z0-9+.-]*:\/\//i.test(ep) ? ep : `http://${ep}`
        const u = new URL(normalized)
        return u.hostname === q || u.host === q
      } catch {
        return ep.includes(q)
      }
    })
  })
  if (matchedHost) {
    return matchedHost.node_id || matchedHost.host_id || matchedHost.label || undefined
  }

  if (/^(?:\d{1,3}\.){3}\d{1,3}$/.test(q) || q.includes(':')) {
    return undefined
  }
  return q
}

/**
 * Resolve display label and reachability for a federated remote block.
 * Returns `hostLabel: null` when the block runs on the local daemon.
 */
export function resolveBlockHostStatus(
  block: BlockView | undefined,
  model: Pick<ObjectModelState, 'hosts' | 'hostReachability' | 'serverStatus'>,
): { hostLabel: string | null; reachable: boolean } {
  if (!block) return { hostLabel: null, reachable: true }
  const localHostId = model.serverStatus?.host_id
  const localNodeId = model.serverStatus?.node_id
  const remoteHostId = block.host_id?.trim() || ''
  const remoteNodeId = block.node_id?.trim() || ''
  const isLocal =
    (!remoteHostId && !remoteNodeId) ||
    (Boolean(localHostId) && remoteHostId === localHostId) ||
    (Boolean(localNodeId) && remoteNodeId === localNodeId)

  let hostLabel: string | null = null
  let hostOnline = true

  if (!isLocal) {
    const matched = model.hosts.find(
      (h) =>
        (remoteNodeId && h.node_id === remoteNodeId) ||
        (remoteHostId && (h.host_id === remoteHostId || h.id === remoteHostId)),
    )
    hostLabel = matched?.label || remoteHostId || remoteNodeId || null
    if (matched && matched.online === false) hostOnline = false
  }

  const reachOverride =
    (remoteNodeId && remoteNodeId in model.hostReachability
      ? model.hostReachability[remoteNodeId]
      : undefined) ??
    (remoteHostId && remoteHostId in model.hostReachability
      ? model.hostReachability[remoteHostId]
      : undefined)

  const reachable = block.reachable !== false && reachOverride !== false && hostOnline
  return { hostLabel, reachable }
}

function splitDirectionWeight(node: ViewLayoutNode | null | undefined, dir: SplitDirection): number {
  if (!node) return 0
  if (node.block_id) return 1
  if (!node.split) return 1
  if (node.split.direction === dir) {
    return splitDirectionWeight(node.split.before, dir) + splitDirectionWeight(node.split.after, dir)
  }
  return 1
}

export interface BalancedSplitResize {
  splitId: string
  direction: SplitDirection
  beforeBlockId: string
  afterBlockId: string
  ratio: number
}

/**
 * Compute balanced split ratios for every split in a v2.1 layout tree,
 * producing exact `session.resize_pane` payloads (e.g. equal halves / thirds).
 */
export function collectBalancedSplitUpdates(
  node: ViewLayoutNode | null | undefined,
  out: BalancedSplitResize[] = [],
): BalancedSplitResize[] {
  if (!node || !node.split) return out
  const sp = node.split
  const bw = Math.max(1, splitDirectionWeight(sp.before, sp.direction))
  const aw = Math.max(1, splitDirectionWeight(sp.after, sp.direction))
  const targetRatio = Math.max(0.12, Math.min(0.88, Math.round((bw / (bw + aw)) * 1000) / 1000))
  const beforeBlockId = rightmostBlockId(sp.before)
  const afterBlockId = leftmostBlockId(sp.after)
  if (beforeBlockId && afterBlockId && Math.abs((sp.ratio || 0.5) - targetRatio) > 0.005) {
    out.push({
      splitId: sp.split_id,
      direction: sp.direction,
      beforeBlockId,
      afterBlockId,
      ratio: targetRatio,
    })
  }
  collectBalancedSplitUpdates(sp.before, out)
  collectBalancedSplitUpdates(sp.after, out)
  return out
}

export function balanceLayoutRatios(node: ViewLayoutNode | null): ViewLayoutNode | null {
  if (!node || !node.split) return node
  const sp = node.split
  const bw = Math.max(1, splitDirectionWeight(sp.before, sp.direction))
  const aw = Math.max(1, splitDirectionWeight(sp.after, sp.direction))
  const targetRatio = Math.max(0.12, Math.min(0.88, Math.round((bw / (bw + aw)) * 1000) / 1000))
  const before = balanceLayoutRatios(sp.before) ?? sp.before
  const after = balanceLayoutRatios(sp.after) ?? sp.after
  return { ...node, split: { ...sp, ratio: targetRatio, before, after } }
}

// ---------------------------------------------------------------------------
// Selectors
// ---------------------------------------------------------------------------

export function getActiveSessionView(model: ObjectModelState): SessionView | null {
  if (model.activeSessionId && model.views[model.activeSessionId]) {
    return model.views[model.activeSessionId]
  }
  const firstId = model.sessions[0]?.session_id
  return firstId ? model.views[firstId] ?? null : null
}

export function getActiveWindowView(model: ObjectModelState): WindowView | null {
  const sv = getActiveSessionView(model)
  if (!sv || sv.windows.length === 0) return null
  if (sv.active_window_id) {
    const hit = sv.windows.find((w) => w.window_id === sv.active_window_id)
    if (hit) return hit
  }
  return sv.windows[0] ?? null
}

export function getTiledLayer(win: WindowView | null): LayerView | null {
  if (!win || win.layers.length === 0) return null
  return win.layers.find((l) => l.kind === 'tiled') ?? win.layers[0] ?? null
}

export function getFloatingLayers(win: WindowView | null): LayerView[] {
  if (!win || win.layers.length <= 1) return []
  return win.layers.filter((l) => l.kind === 'floating')
}

export function collectLayoutBlockIds(node: ViewLayoutNode | null | undefined, out: string[] = []): string[] {
  if (!node) return out
  if (node.block_id) {
    out.push(node.block_id)
    return out
  }
  if (node.split) {
    collectLayoutBlockIds(node.split.before, out)
    collectLayoutBlockIds(node.split.after, out)
  }
  return out
}

export function getWindowBlockIds(win: WindowView | null): string[] {
  if (!win) return []
  const ids: string[] = []
  for (const layer of win.layers) {
    if (layer.layout) collectLayoutBlockIds(layer.layout, ids)
    else for (const b of layer.blocks) ids.push(b.block_id)
  }
  return ids
}

export function findBlockLocation(
  model: ObjectModelState,
  blockId: string,
): {
  sessionId: string
  windowId: string
  layerId: string
  layerKind: 'tiled' | 'floating'
  block: BlockView
} | null {
  for (const view of Object.values(model.views)) {
    for (const win of view.windows) {
      for (const layer of win.layers) {
        const block = layer.blocks.find((b) => b.block_id === blockId)
        if (block) {
          return {
            sessionId: view.session_id,
            windowId: win.window_id,
            layerId: layer.layer_id,
            layerKind: layer.kind,
            block,
          }
        }
      }
    }
  }
  return null
}

function leftmostBlockId(node: ViewLayoutNode | null | undefined): string | null {
  if (!node) return null
  if (node.block_id) return node.block_id
  return node.split ? leftmostBlockId(node.split.before) ?? leftmostBlockId(node.split.after) : null
}

function rightmostBlockId(node: ViewLayoutNode | null | undefined): string | null {
  if (!node) return null
  if (node.block_id) return node.block_id
  return node.split ? rightmostBlockId(node.split.after) ?? rightmostBlockId(node.split.before) : null
}

/**
 * Resolve `before_block_id` and `after_block_id` required by M3 `session.resize_pane`.
 */
export function findSplitAdjacentBlocks(
  node: ViewLayoutNode | null | undefined,
  splitId: string,
): { direction: SplitDirection; beforeBlockId: string; afterBlockId: string } | null {
  if (!node || !node.split) return null
  if (node.split.split_id === splitId) {
    const beforeBlockId = rightmostBlockId(node.split.before)
    const afterBlockId = leftmostBlockId(node.split.after)
    if (!beforeBlockId || !afterBlockId) return null
    return { direction: node.split.direction, beforeBlockId, afterBlockId }
  }
  return (
    findSplitAdjacentBlocks(node.split.before, splitId) ??
    findSplitAdjacentBlocks(node.split.after, splitId)
  )
}

export function updateSplitRatioInLayout(
  node: ViewLayoutNode | null,
  splitId: string,
  ratio: number,
): ViewLayoutNode | null {
  if (!node || !node.split) return node
  const nextRatio = node.split.split_id === splitId ? Math.max(0.1, Math.min(0.9, ratio)) : node.split.ratio
  const before = updateSplitRatioInLayout(node.split.before, splitId, ratio) ?? node.split.before
  const after = updateSplitRatioInLayout(node.split.after, splitId, ratio) ?? node.split.after
  if (nextRatio === node.split.ratio && before === node.split.before && after === node.split.after) {
    return node
  }
  return { ...node, split: { ...node.split, ratio: nextRatio, before, after } }
}

// ---------------------------------------------------------------------------
// Reducers
// ---------------------------------------------------------------------------

export function applyBootstrap(model: ObjectModelState, resp: BootstrapResponse): ObjectModelState {
  const sessions = Array.isArray(resp.attach_all?.sessions) ? [...resp.attach_all.sessions] : []
  const views: Record<string, SessionView> = {}
  const attachedList = [
    ...(resp.attached_sessions ?? []),
    ...(resp.selected_session ? [resp.selected_session] : []),
  ]
  for (const item of attachedList) {
    if (item?.view?.session_id) {
      views[item.view.session_id] = item.view
    }
  }

  let activeSessionId = model.activeSessionId
  if (!activeSessionId || !sessions.some((s) => s.session_id === activeSessionId)) {
    activeSessionId =
      resp.selected_session?.session?.session_id ??
      attachedList[0]?.session?.session_id ??
      sessions[0]?.session_id ??
      null
  }

  return {
    ...model,
    clientId: resp.client_id || model.clientId,
    serverStatus: resp.server_status ?? model.serverStatus,
    sessions,
    views,
    activeSessionId,
  }
}

export function applySessionView(model: ObjectModelState, view: SessionView): ObjectModelState {
  const existing = model.views[view.session_id]
  if (existing && view.revision < existing.revision) return model

  const sessions = model.sessions.some((s) => s.session_id === view.session_id)
    ? model.sessions.map((s) => (s.session_id === view.session_id ? { ...s, label: view.label } : s))
    : [...model.sessions, { session_id: view.session_id, label: view.label }]

  const nextActive = model.activeSessionId ?? view.session_id
  return {
    ...model,
    sessions,
    activeSessionId: nextActive,
    views: { ...model.views, [view.session_id]: view },
  }
}

export function recordFocusPlace(
  model: ObjectModelState,
  place: FocusPlace,
  opts?: { preserveForwardStack?: boolean },
): ObjectModelState {
  const top = model.focusHistory[model.focusHistory.length - 1]
  if (
    top &&
    top.sessionId === place.sessionId &&
    top.windowId === place.windowId &&
    top.blockId === place.blockId
  ) {
    return model
  }
  const nextHistory = [...model.focusHistory, place].slice(-128)
  const prevMeta = model.blockMeta[place.blockId]
  const blockMeta =
    prevMeta && prevMeta.unread
      ? { ...model.blockMeta, [place.blockId]: { ...prevMeta, unread: false } }
      : model.blockMeta
  return {
    ...model,
    focusHistory: nextHistory,
    focusForwardStack: opts?.preserveForwardStack ? model.focusForwardStack : [],
    focusHistoryCursor: null,
    blockMeta,
  }
}

export function markBlockRead(model: ObjectModelState, blockId: string): ObjectModelState {
  const prev = model.blockMeta[blockId]
  if (!prev || !prev.unread) return model
  return {
    ...model,
    blockMeta: { ...model.blockMeta, [blockId]: { ...prev, unread: false } },
  }
}

export function applyBlockEvent(
  model: ObjectModelState,
  blockEv: BlockEventPayload,
): { model: ObjectModelState; desktopNotification?: DesktopNotificationPayload } {
  if (!isTerminalCreator(blockEv.creator_name)) return { model }
  const blockId = blockEv.block_id
  const prev = model.blockMeta[blockId] ?? emptyBlockMeta(blockId)
  const activeWin = getActiveWindowView(model)
  const isFocused = activeWin?.focused_block_id === blockId
  const p = (blockEv.payload ?? {}) as Record<string, unknown>

  let next = prev
  let desktopNotification: DesktopNotificationPayload | undefined

  switch (blockEv.name) {
    case 'program_status_changed': {
      const id = typeof p.id === 'string' ? p.id : ''
      const rec = p.record as ProgramStatusRecord | undefined
      if (rec && typeof rec === 'object') {
        next = applyProgramStatusRecord(prev, id, rec, isFocused)
      }
      break
    }
    case 'program_status_removed': {
      const ids = Array.isArray(p.ids) ? p.ids.filter((x): x is string => typeof x === 'string') : []
      next = removeProgramStatusIds(prev, ids)
      break
    }
    case 'progress_report': {
      const state = typeof p.state === 'string' ? p.state : 'clear'
      const rawProg = typeof p.progress === 'number' && p.progress >= 0 ? Math.min(100, p.progress) : null
      next = {
        ...prev,
        progress:
          state === 'clear' || state === 'remove' || state === 'hidden'
            ? null
            : { state, progress: rawProg, updatedAt: Date.now() },
      }
      break
    }
    case 'semantic_prompt': {
      const sp = p as unknown as SemanticPromptPayload
      next = {
        ...prev,
        semanticPrompt: {
          phase: sp.kind || 'prompt_start',
          promptKind: sp.prompt_kind,
          exitCode: typeof sp.exit_code === 'number' ? sp.exit_code : prev.semanticPrompt?.exitCode,
          command: typeof sp.command === 'string' ? sp.command : prev.semanticPrompt?.command,
          updatedAt: Date.now(),
        },
      }
      break
    }
    case 'title_changed': {
      if (typeof p.title === 'string') next = { ...prev, title: p.title }
      break
    }
    case 'pwd_changed': {
      if (typeof p.pwd === 'string') next = { ...prev, pwd: p.pwd }
      break
    }
    case 'child_exited': {
      const exitCode = typeof p.exit_code === 'number' ? p.exit_code : 0
      next = {
        ...prev,
        lastExit: { exit_code: exitCode, error: typeof p.error === 'string' ? p.error : undefined },
        unread: prev.unread || (!isFocused && exitCode !== 0),
      }
      break
    }
    case 'desktop_notification': {
      const title = typeof p.title === 'string' ? p.title : ''
      const body = typeof p.body === 'string' ? p.body : ''
      if (title || body) {
        desktopNotification = { title, body }
        next = {
          ...prev,
          lastNotification: { title, body, at: Date.now() },
          unread: prev.unread || !isFocused,
        }
      }
      break
    }
    case 'program_resume_changed': {
      const rawRecords = Array.isArray(p.records)
        ? p.records.filter((r): r is Record<string, unknown> => Boolean(r && typeof r === 'object'))
        : []
      const reason = typeof p.reason === 'string' ? p.reason : 'changed'
      next = {
        ...prev,
        programResume:
          rawRecords.length > 0
            ? { records: rawRecords, reason, updatedAt: Date.now() }
            : null,
      }
      break
    }
    case 'bell': {
      next = {
        ...prev,
        bellCount: (prev.bellCount ?? 0) + 1,
        lastBellAt: Date.now(),
        unread: prev.unread || !isFocused,
      }
      break
    }
    default:
      return { model }
  }

  return {
    model: { ...model, blockMeta: { ...model.blockMeta, [blockId]: next } },
    desktopNotification,
  }
}

/**
 * Apply a `TERM_EVENT` (0x08) terminal metadata/lifecycle payload directly from the data stream.
 */
export function applyTermMetadataEvent(
  model: ObjectModelState,
  blockId: string,
  payload: Record<string, unknown>,
): { model: ObjectModelState; desktopNotification?: DesktopNotificationPayload } {
  const type = typeof payload.type === 'string' ? payload.type : ''
  const prev = model.blockMeta[blockId] ?? emptyBlockMeta(blockId)
  const activeWin = getActiveWindowView(model)
  const isFocused = activeWin?.focused_block_id === blockId

  switch (type) {
    case 'program_status': {
      const rec = payload.record as ProgramStatusRecord | undefined
      if (!rec || typeof rec !== 'object') return { model }
      const id = typeof rec.id === 'string' ? rec.id : ''
      const next = applyProgramStatusRecord(prev, id, rec, isFocused)
      return { model: { ...model, blockMeta: { ...model.blockMeta, [blockId]: next } } }
    }
    case 'semantic_prompt': {
      return applyBlockEvent(model, {
        block_id: blockId,
        creator_name: 'kore.terminal',
        name: 'semantic_prompt',
        payload,
      })
    }
    case 'progress': {
      const pr = payload as unknown as ProgressReportPayload
      return applyBlockEvent(model, {
        block_id: blockId,
        creator_name: 'kore.terminal',
        name: 'progress_report',
        payload: { state: pr.state, progress: pr.progress },
      })
    }
    case 'notification': {
      return applyBlockEvent(model, {
        block_id: blockId,
        creator_name: 'kore.terminal',
        name: 'desktop_notification',
        payload: {
          title: typeof payload.title === 'string' ? payload.title : '',
          body: typeof payload.body === 'string' ? payload.body : String(payload.message ?? ''),
        },
      })
    }
    case 'title': {
      if (typeof payload.title === 'string') {
        return {
          model: { ...model, blockMeta: { ...model.blockMeta, [blockId]: { ...prev, title: payload.title } } },
        }
      }
      return { model }
    }
    case 'child_exited': {
      return applyBlockEvent(model, {
        block_id: blockId,
        creator_name: 'kore.terminal',
        name: 'child_exited',
        payload,
      })
    }
    case 'session_dormant': {
      return {
        model: { ...model, blockMeta: { ...model.blockMeta, [blockId]: { ...prev, dormant: true } } },
      }
    }
    case 'session_woken': {
      return {
        model: { ...model, blockMeta: { ...model.blockMeta, [blockId]: { ...prev, dormant: false } } },
      }
    }
    case 'program_resume':
    case 'program_resume_changed': {
      return applyBlockEvent(model, {
        block_id: blockId,
        creator_name: 'kore.terminal',
        name: 'program_resume_changed',
        payload,
      })
    }
    case 'bell': {
      return applyBlockEvent(model, {
        block_id: blockId,
        creator_name: 'kore.terminal',
        name: 'bell',
        payload,
      })
    }
    default:
      return { model }
  }
}

export function applyControlEvent(
  model: ObjectModelState,
  ev: ControlEvent,
): {
  model: ObjectModelState
  staleSessionIds: string[]
  desktopNotification?: DesktopNotificationPayload
} {
  const staleSessionIds: string[] = []
  let next = model
  let desktopNotification: DesktopNotificationPayload | undefined

  switch (ev.type) {
    case 'session_created': {
      const s = (ev.payload as { session?: SessionSummary })?.session
      if (s?.session_id) {
        const exists = next.sessions.some((x) => x.session_id === s.session_id)
        const sessions = exists
          ? next.sessions.map((x) => (x.session_id === s.session_id ? s : x))
          : [...next.sessions, s]
        next = { ...next, sessions, activeSessionId: next.activeSessionId ?? s.session_id }
        staleSessionIds.push(s.session_id)
      }
      break
    }
    case 'session_destroyed': {
      const sid = (ev.payload as { session_id?: string })?.session_id
      if (sid) {
        const sessions = next.sessions.filter((s) => s.session_id !== sid)
        const views = { ...next.views }
        delete views[sid]
        const blocksBySession = { ...next.blocksBySession }
        delete blocksBySession[sid]
        const activeSessionId =
          next.activeSessionId === sid ? sessions[0]?.session_id ?? null : next.activeSessionId
        next = { ...next, sessions, views, blocksBySession, activeSessionId }
      }
      break
    }
    case 'session_moved': {
      const p = ev.payload as { session_id?: string; before_session_id?: string | null }
      if (p?.session_id) {
        const item = next.sessions.find((s) => s.session_id === p.session_id)
        if (item) {
          const rest = next.sessions.filter((s) => s.session_id !== p.session_id)
          if (p.before_session_id) {
            const idx = rest.findIndex((s) => s.session_id === p.before_session_id)
            if (idx >= 0) rest.splice(idx, 0, item)
            else rest.push(item)
          } else {
            rest.push(item)
          }
          next = { ...next, sessions: rest }
        }
      }
      break
    }
    case 'hosts_changed': {
      const hosts = (ev.payload as { hosts?: HostEntry[] })?.hosts
      if (Array.isArray(hosts)) next = { ...next, hosts }
      break
    }
    case 'host_reachability_changed': {
      const p = ev.payload as { node_id?: string; online?: boolean }
      if (p?.node_id) {
        next = {
          ...next,
          hostReachability: { ...next.hostReachability, [p.node_id]: Boolean(p.online) },
          hosts: next.hosts.map((h) => (h.node_id === p.node_id ? { ...h, online: Boolean(p.online) } : h)),
        }
      }
      break
    }
    case 'session_event': {
      const env = ev.payload as { session_id?: string; event?: { type: string; payload?: Record<string, unknown> } }
      const sid = env?.session_id
      const inner = env?.event
      if (!sid || !inner) break
      const view = next.views[sid]

      switch (inner.type) {
        case 'session_view_changed': {
          const rev = typeof inner.payload?.revision === 'number' ? inner.payload.revision : 0
          if (!view || rev > view.revision) staleSessionIds.push(sid)
          break
        }
        case 'session_label_changed': {
          const label = typeof inner.payload?.label === 'string' ? inner.payload.label : ''
          next = {
            ...next,
            sessions: next.sessions.map((s) => (s.session_id === sid ? { ...s, label } : s)),
            views: view ? { ...next.views, [sid]: { ...view, label } } : next.views,
          }
          break
        }
        case 'window_label_changed': {
          const wid = typeof inner.payload?.window_id === 'string' ? inner.payload.window_id : ''
          const label = typeof inner.payload?.label === 'string' ? inner.payload.label : ''
          if (view && wid) {
            next = {
              ...next,
              views: {
                ...next.views,
                [sid]: {
                  ...view,
                  windows: view.windows.map((w) => (w.window_id === wid ? { ...w, label } : w)),
                },
              },
            }
          }
          break
        }
        case 'active_window_changed': {
          const wid = typeof inner.payload?.window_id === 'string' ? inner.payload.window_id : null
          if (view) {
            next = {
              ...next,
              views: { ...next.views, [sid]: { ...view, active_window_id: wid } },
            }
          }
          break
        }
        case 'window_created':
        case 'window_closed':
        case 'block_created':
        case 'block_closed': {
          if (inner.type === 'block_closed') {
            const bid = typeof inner.payload?.block_id === 'string' ? inner.payload.block_id : ''
            if (bid && bid in next.blockMeta) {
              const blockMeta = { ...next.blockMeta }
              delete blockMeta[bid]
              next = { ...next, blockMeta }
            }
          }
          staleSessionIds.push(sid)
          break
        }
        case 'block_owner_changed': {
          const bid = typeof inner.payload?.block_id === 'string' ? inner.payload.block_id : ''
          const owner = typeof inner.payload?.owner === 'string' ? inner.payload.owner : null
          if (view && bid) {
            next = {
              ...next,
              views: {
                ...next.views,
                [sid]: {
                  ...view,
                  windows: view.windows.map((w) => ({
                    ...w,
                    layers: w.layers.map((l) => ({
                      ...l,
                      blocks: l.blocks.map((b) => (b.block_id === bid ? { ...b, owner } : b)),
                    })),
                  })),
                },
              },
            }
          }
          break
        }
        case 'block_config_changed': {
          const bid = typeof inner.payload?.block_id === 'string' ? inner.payload.block_id : ''
          const cfgRaw = inner.payload?.panel_config
          const cfg =
            cfgRaw && typeof cfgRaw === 'object' && !Array.isArray(cfgRaw)
              ? (cfgRaw as PanelConfig)
              : null
          if (view && bid) {
            next = updateBlockConfigInModel(next, sid, bid, cfg, false)
          }
          break
        }
        case 'block_event': {
          const be = inner.payload as unknown as BlockEventPayload
          if (be?.block_id) {
            const res = applyBlockEvent(next, be)
            next = res.model
            desktopNotification = res.desktopNotification
          }
          break
        }
        default:
          break
      }
      break
    }
    default:
      break
  }

  return { model: next, staleSessionIds, desktopNotification }
}

/**
 * Group all placed blocks across attached sessions by their OSC 7501 state
 * (`blocked` -> `error` -> `done` -> `working` -> `idle`) for the Sidebar Activity tab.
 */
export function groupBlocksByActivity(
  model: ObjectModelState,
): Record<ProgramStatusStateKind, ActivityGroupItem[]> {
  const groups: Record<ProgramStatusStateKind, ActivityGroupItem[]> = {
    blocked: [],
    error: [],
    done: [],
    working: [],
    idle: [],
  }

  for (const summary of model.sessions) {
    const view = model.views[summary.session_id]
    if (!view) continue
    for (const win of view.windows) {
      for (const layer of win.layers) {
        for (const block of layer.blocks) {
          const meta = model.blockMeta[block.block_id]
          const state = meta?.activityState ?? 'idle'
          const progress =
            meta?.primaryStatus?.progress ??
            meta?.progress?.progress ??
            null
          const updatedAt = Math.max(
            meta?.primaryStatus?.updated_at ? parseTimestampMs(meta.primaryStatus.updated_at) : 0,
            meta?.semanticPrompt?.updatedAt ?? 0,
            meta?.progress?.updatedAt ?? 0,
            meta?.lastBellAt ?? 0,
          )
          groups[state].push({
            sessionId: summary.session_id,
            sessionLabel: summary.label || 'default',
            windowId: win.window_id,
            windowLabel: win.label || 'Window',
            blockId: block.block_id,
            blockLabel: meta?.title || block.label || block.block_id.slice(0, 12),
            state,
            record: meta?.primaryStatus ?? null,
            unread: Boolean(meta?.unread),
            progress: typeof progress === 'number' ? progress : null,
            progressState: meta?.progress?.state ?? null,
            lastBellAt: meta?.lastBellAt,
            exitCode: meta?.lastExit?.exit_code ?? meta?.semanticPrompt?.exitCode,
            updatedAt,
          })
        }
      }
    }
  }

  for (const key of Object.keys(groups) as ProgramStatusStateKind[]) {
    groups[key].sort((a, b) => b.updatedAt - a.updatedAt)
  }
  return groups
}

// ---------------------------------------------------------------------------
// Polymorphic Panel Config & Local Fallback Helpers
// ---------------------------------------------------------------------------

export function isLocalVirtualId(id?: string | null): boolean {
  return Boolean(id && id.startsWith('local:'))
}

export function updateBlockConfigInModel(
  model: ObjectModelState,
  sessionId: string,
  blockId: string,
  panelConfig: PanelConfig | null,
  merge = false,
): ObjectModelState {
  const view = model.views[sessionId]
  if (!view) return model
  let changed = false

  const nextWindows = view.windows.map((w) => {
    let winChanged = false
    const nextLayers = w.layers.map((l) => {
      let layerChanged = false
      const nextBlocks = l.blocks.map((b) => {
        if (b.block_id !== blockId) return b
        layerChanged = true
        let nextCfg: PanelConfig | undefined
        if (panelConfig === null) {
          nextCfg = undefined
        } else if (merge) {
          const merged: PanelConfig = { ...(b.panel_config ?? {}), ...panelConfig }
          for (const [k, v] of Object.entries(merged)) {
            if (v === undefined || v === null || v === '') delete merged[k]
          }
          nextCfg = Object.keys(merged).length > 0 ? merged : undefined
        } else {
          const cleaned: PanelConfig = {}
          for (const [k, v] of Object.entries(panelConfig)) {
            if (v !== undefined && v !== null && v !== '') cleaned[k] = v
          }
          nextCfg = Object.keys(cleaned).length > 0 ? cleaned : undefined
        }
        return { ...b, panel_config: nextCfg }
      })
      if (!layerChanged) return l
      winChanged = true
      return { ...l, blocks: nextBlocks }
    })
    if (!winChanged) return w
    changed = true
    return { ...w, layers: nextLayers }
  })

  if (!changed) return model
  return {
    ...model,
    views: {
      ...model.views,
      [sessionId]: { ...view, windows: nextWindows },
    },
  }
}

function makePolymorphicBlockView(opts: {
  blockId: string
  flavor: PanelFlavorInput
  label?: string
  panelConfig?: PanelConfig
  hostId?: string
}): BlockView {
  const kind = resolvePanelKind({ flavor: opts.flavor })
  const creator_name =
    kind === 'file'
      ? FILE_CREATOR
      : kind === 'browser'
        ? BROWSER_CREATOR
        : kind === 'terminal'
          ? TERMINAL_CREATOR
          : CUSTOM_PANEL_CREATOR
  return {
    block_id: opts.blockId,
    label:
      opts.label ||
      (kind === 'file'
        ? opts.panelConfig?.path || 'Files'
        : kind === 'browser'
          ? opts.panelConfig?.url || 'Browser'
          : 'Panel'),
    creator_name,
    flavor: canonicalPanelFlavor(opts.flavor),
    panel_config: opts.panelConfig,
    host_id: opts.hostId,
    reachable: true,
  }
}

function splitViewLayoutNode(
  node: ViewLayoutNode,
  anchorBlockId: string,
  newBlockId: string,
  direction: SplitDirection,
  splitId: string,
): { node: ViewLayoutNode; inserted: boolean } {
  if (node.block_id) {
    if (node.block_id !== anchorBlockId) return { node, inserted: false }
    const [x, y, w, h] = node.rect
    const beforeRect: Rect =
      direction === 'horizontal' ? [x, y, w / 2, h] : [x, y, w, h / 2]
    const afterRect: Rect =
      direction === 'horizontal' ? [x + w / 2, y, w / 2, h] : [x, y + h / 2, w, h / 2]
    return {
      inserted: true,
      node: {
        rect: node.rect,
        split: {
          split_id: splitId,
          direction,
          ratio: 0.5,
          before: { rect: beforeRect, block_id: anchorBlockId },
          after: { rect: afterRect, block_id: newBlockId },
        },
      },
    }
  }
  if (!node.split) return { node, inserted: false }
  const left = splitViewLayoutNode(node.split.before, anchorBlockId, newBlockId, direction, splitId)
  if (left.inserted) {
    return {
      inserted: true,
      node: { ...node, split: { ...node.split, before: left.node } },
    }
  }
  const right = splitViewLayoutNode(node.split.after, anchorBlockId, newBlockId, direction, splitId)
  if (right.inserted) {
    return {
      inserted: true,
      node: { ...node, split: { ...node.split, after: right.node } },
    }
  }
  return { node, inserted: false }
}

function removeBlockFromViewLayout(
  node: ViewLayoutNode | null,
  blockId: string,
): ViewLayoutNode | null {
  if (!node) return null
  if (node.block_id) {
    return node.block_id === blockId ? null : node
  }
  if (!node.split) return node
  const before = removeBlockFromViewLayout(node.split.before, blockId)
  const after = removeBlockFromViewLayout(node.split.after, blockId)
  if (!before && !after) return null
  if (!before) return { ...after!, rect: node.rect }
  if (!after) return { ...before, rect: node.rect }
  if (before === node.split.before && after === node.split.after) return node
  return { ...node, split: { ...node.split, before, after } }
}

/**
 * Fallback for legacy daemons that do not yet support non-terminal flavors:
 * inserts a client-virtual polymorphic Tab directly into the active v2.1 SessionView.
 */
export function insertLocalPolymorphicWindow(
  model: ObjectModelState,
  opts: {
    sessionId?: string
    windowId: string
    blockId: string
    layerId: string
    flavor: PanelFlavorInput
    label?: string
    panelConfig?: PanelConfig
    hostId?: string
  },
): ObjectModelState {
  const sid = opts.sessionId ?? getActiveSessionView(model)?.session_id ?? 'local:session:default'
  const block = makePolymorphicBlockView(opts)
  const newWin: WindowView = {
    window_id: opts.windowId,
    label: block.label,
    focused_block_id: opts.blockId,
    layers: [
      {
        layer_id: opts.layerId,
        kind: 'tiled',
        bounds: FULL_RECT,
        layout: { rect: FULL_RECT, block_id: opts.blockId },
        blocks: [block],
      },
    ],
  }
  const existingView = model.views[sid]
  const nextView: SessionView = existingView
    ? {
        ...existingView,
        active_window_id: newWin.window_id,
        windows: [...existingView.windows, newWin],
      }
    : {
        revision: 0,
        session_id: sid,
        label: 'default',
        active_window_id: newWin.window_id,
        windows: [newWin],
      }
  const hasSession = model.sessions.some((s) => s.session_id === sid)
  return {
    ...model,
    activeSessionId: sid,
    sessions: hasSession ? model.sessions : [...model.sessions, { session_id: sid, label: nextView.label }],
    views: { ...model.views, [sid]: nextView },
  }
}

/**
 * Fallback for legacy daemons: splits the anchor block inside the active Tab's SplitTree
 * with a client-virtual polymorphic panel (`file` / `browser`).
 */
export function splitWithLocalPolymorphicBlock(
  model: ObjectModelState,
  opts: {
    sessionId: string
    windowId: string
    anchorBlockId?: string
    blockId: string
    splitId: string
    direction: SplitDirection
    flavor: PanelFlavorInput
    label?: string
    panelConfig?: PanelConfig
    hostId?: string
  },
): ObjectModelState {
  const view = model.views[opts.sessionId]
  if (!view) return model
  const block = makePolymorphicBlockView(opts)

  const nextWindows = view.windows.map((w) => {
    if (w.window_id !== opts.windowId) return w
    const tiled = getTiledLayer(w)
    if (!tiled) return w
    const anchor = opts.anchorBlockId || w.focused_block_id || tiled.blocks[0]?.block_id
    let nextLayout: ViewLayoutNode
    if (tiled.layout && anchor) {
      const res = splitViewLayoutNode(tiled.layout, anchor, opts.blockId, opts.direction, opts.splitId)
      nextLayout = res.inserted
        ? res.node
        : {
            rect: FULL_RECT,
            split: {
              split_id: opts.splitId,
              direction: opts.direction,
              ratio: 0.5,
              before: tiled.layout,
              after: { rect: FULL_RECT, block_id: opts.blockId },
            },
          }
    } else {
      nextLayout = { rect: FULL_RECT, block_id: opts.blockId }
    }
    return {
      ...w,
      focused_block_id: opts.blockId,
      layers: w.layers.map((l) =>
        l.layer_id === tiled.layer_id
          ? { ...l, layout: nextLayout, blocks: [...l.blocks, block] }
          : l,
      ),
    }
  })

  return {
    ...model,
    activeSessionId: opts.sessionId,
    views: {
      ...model.views,
      [opts.sessionId]: { ...view, active_window_id: opts.windowId, windows: nextWindows },
    },
  }
}

export function addLocalFloatingPolymorphicBlock(
  model: ObjectModelState,
  opts: {
    sessionId: string
    windowId: string
    layerId: string
    blockId: string
    bounds: Rect
    flavor: PanelFlavorInput
    label?: string
    panelConfig?: PanelConfig
    hostId?: string
  },
): ObjectModelState {
  const view = model.views[opts.sessionId]
  if (!view) return model
  const block = makePolymorphicBlockView(opts)
  const floatLayer: LayerView = {
    layer_id: opts.layerId,
    kind: 'floating',
    bounds: opts.bounds,
    layout: { rect: opts.bounds, block_id: opts.blockId },
    blocks: [block],
    state: 'normal',
  }
  const nextWindows = view.windows.map((w) =>
    w.window_id === opts.windowId
      ? { ...w, focused_block_id: opts.blockId, layers: [...w.layers, floatLayer] }
      : w,
  )
  return {
    ...model,
    activeSessionId: opts.sessionId,
    views: {
      ...model.views,
      [opts.sessionId]: { ...view, active_window_id: opts.windowId, windows: nextWindows },
    },
  }
}

export function closeLocalBlockInModel(
  model: ObjectModelState,
  sessionId: string,
  blockId: string,
): ObjectModelState {
  const view = model.views[sessionId]
  if (!view) return model

  const nextWindows: WindowView[] = []
  for (const w of view.windows) {
    const hasBlock = w.layers.some((l) => l.blocks.some((b) => b.block_id === blockId))
    if (!hasBlock) {
      nextWindows.push(w)
      continue
    }
    const nextLayers: LayerView[] = []
    for (const l of w.layers) {
      const remainingBlocks = l.blocks.filter((b) => b.block_id !== blockId)
      if (l.kind === 'floating' && remainingBlocks.length === 0) continue
      const nextLayout = l.layout ? removeBlockFromViewLayout(l.layout, blockId) : null
      nextLayers.push({ ...l, layout: nextLayout, blocks: remainingBlocks })
    }
    const remainingIds = nextLayers.flatMap((l) => l.blocks.map((b) => b.block_id))
    if (remainingIds.length === 0 && isLocalVirtualId(w.window_id)) {
      continue
    }
    nextWindows.push({
      ...w,
      focused_block_id:
        w.focused_block_id === blockId ? remainingIds[0] ?? null : w.focused_block_id,
      zoomed_block_id: w.zoomed_block_id === blockId ? null : w.zoomed_block_id,
      tiled_zoomed_block_id: w.tiled_zoomed_block_id === blockId ? null : w.tiled_zoomed_block_id,
      layers: nextLayers,
    })
  }

  const nextActiveWin =
    view.active_window_id && nextWindows.some((w) => w.window_id === view.active_window_id)
      ? view.active_window_id
      : nextWindows[0]?.window_id ?? null

  return {
    ...model,
    views: {
      ...model.views,
      [sessionId]: { ...view, active_window_id: nextActiveWin, windows: nextWindows },
    },
  }
}

// ---------------------------------------------------------------------------
// Unified 4-Level Hierarchy Selectors:
// Host Node -> Session (Project) -> Tab (Window) -> Panel (Block)
// ---------------------------------------------------------------------------

export interface HostNodeGroup {
  /** Stable identifier for this Host Node row. */
  nodeKey: string
  /** Friendly display name for the node. */
  label: string
  /** Secondary subtitle (host/endpoint/IP). */
  subtitle?: string
  /** Whether this is the primary connected daemon node. */
  isLocal: boolean
  /** Live reachability / connection state. */
  status: 'online' | 'connecting' | 'offline'
  /** Target host parameter to pass to `createSession({ host })` when creating on this node. */
  targetHost?: string
  /** If this entry represents another saved ServerProfile (not currently active). */
  profileId?: string
  /** Sessions (Projects) grouped under this Host Node. */
  sessions: SessionSummary[]
}

export interface TabPanelDescriptor {
  blockId: string
  kind: PanelKind
  flavor: string
  program: string
  label: string
  focused: boolean
  isFloating: boolean
  activityState: ProgramStatusStateKind
}

function sessionPrimaryRemoteHostId(
  view: SessionView | undefined,
  model: Pick<ObjectModelState, 'hosts' | 'serverStatus'>,
): string | null {
  if (!view) return null
  const localHostId = model.serverStatus?.host_id
  const localNodeId = model.serverStatus?.node_id
  const counts = new Map<string, number>()

  for (const win of view.windows) {
    for (const layer of win.layers) {
      for (const b of layer.blocks) {
        const nid = b.node_id?.trim() || ''
        const hid = b.host_id?.trim() || ''
        if (!nid && !hid) continue
        if ((localHostId && hid === localHostId) || (localNodeId && nid === localNodeId)) continue
        const key = nid || hid
        counts.set(key, (counts.get(key) ?? 0) + 1)
      }
    }
  }
  if (counts.size === 0) return null
  let bestKey: string | null = null
  let bestCount = 0
  for (const [k, c] of counts.entries()) {
    if (c > bestCount) {
      bestKey = k
      bestCount = c
    }
  }
  return bestKey
}

/**
 * Group v2.1 Sessions visibly under their Host Nodes (`Host Node -> Session -> Tab -> Panel`).
 * Includes the primary connected Host Node, any federated peer nodes, and inactive saved ServerProfiles.
 */
export function groupSessionsByHostNode(opts: {
  model: ObjectModelState
  localLabel: string
  localSubtitle?: string
  localStatus: 'online' | 'connecting' | 'offline'
  savedProfiles?: Array<{ id: string; name: string; baseUrl: string }>
  activeProfileId?: string | null
  searchQuery?: string
}): HostNodeGroup[] {
  const { model, localLabel, localSubtitle, localStatus } = opts
  const q = (opts.searchQuery || '').trim().toLowerCase()
  const localHostId = model.serverStatus?.host_id
  const localNodeId = model.serverStatus?.node_id

  const matchesSearch = (s: SessionSummary, nodeLabel: string): boolean => {
    if (!q) return true
    if (nodeLabel.toLowerCase().includes(q)) return true
    if ((s.label || s.session_id).toLowerCase().includes(q)) return true
    const view = model.views[s.session_id]
    if (!view) return false
    return view.windows.some(
      (w) =>
        (w.label || '').toLowerCase().includes(q) ||
        w.layers.some((l) =>
          l.blocks.some((b) => {
            const meta = model.blockMeta[b.block_id]
            const cfgPath = typeof b.panel_config?.path === 'string' ? b.panel_config.path : ''
            const cfgUrl = typeof b.panel_config?.url === 'string' ? b.panel_config.url : ''
            return `${b.label} ${b.flavor || ''} ${meta?.title || ''} ${meta?.pwd || ''} ${cfgPath} ${cfgUrl}`
              .toLowerCase()
              .includes(q)
          }),
        ),
    )
  }

  const localGroup: HostNodeGroup = {
    nodeKey: `local:${localNodeId || localHostId || 'self'}`,
    label: localLabel || 'Local',
    subtitle: localSubtitle,
    isLocal: true,
    status: localStatus,
    targetHost: undefined,
    sessions: [],
  }

  const remoteByKey = new Map<string, HostNodeGroup>()

  // Seed configured federated peer hosts (excluding local)
  for (const h of model.hosts) {
    const nid = h.node_id?.trim() || ''
    const hid = h.host_id?.trim() || ''
    if ((localNodeId && nid === localNodeId) || (localHostId && hid === localHostId)) continue
    const key = nid || hid || h.id || h.label
    if (!key || remoteByKey.has(key)) continue
    const reachOverride =
      (nid && nid in model.hostReachability ? model.hostReachability[nid] : undefined) ??
      (hid && hid in model.hostReachability ? model.hostReachability[hid] : undefined)
    const online = reachOverride !== undefined ? reachOverride : h.online !== false
    remoteByKey.set(key, {
      nodeKey: `remote:${key}`,
      label: h.label || hid || nid || key,
      subtitle: h.endpoints?.[0]?.replace(/^https?:\/\//, ''),
      isLocal: false,
      status: online ? 'online' : 'offline',
      targetHost: nid || hid || h.label,
      sessions: [],
    })
  }

  // Place each Session under its Host Node
  for (const sess of model.sessions) {
    const view = model.views[sess.session_id]
    const remoteKey = sessionPrimaryRemoteHostId(view, model)
    if (remoteKey) {
      let group = remoteByKey.get(remoteKey)
      if (!group) {
        const reach =
          remoteKey in model.hostReachability ? model.hostReachability[remoteKey] : true
        group = {
          nodeKey: `remote:${remoteKey}`,
          label: remoteKey,
          isLocal: false,
          status: reach ? 'online' : 'offline',
          targetHost: remoteKey,
          sessions: [],
        }
        remoteByKey.set(remoteKey, group)
      }
      if (matchesSearch(sess, group.label)) {
        group.sessions.push(sess)
      }
    } else if (matchesSearch(sess, localGroup.label)) {
      localGroup.sessions.push(sess)
    }
  }

  const out: HostNodeGroup[] = []
  if (!q || localGroup.sessions.length > 0 || localGroup.label.toLowerCase().includes(q)) {
    out.push(localGroup)
  }

  for (const group of remoteByKey.values()) {
    if (!q || group.sessions.length > 0 || group.label.toLowerCase().includes(q)) {
      out.push(group)
    }
  }

  // Append other saved ServerProfiles as quick-switchable Host Nodes right in the tree
  if (opts.savedProfiles) {
    for (const prof of opts.savedProfiles) {
      if (prof.id === opts.activeProfileId) continue
      if (q && !`${prof.name} ${prof.baseUrl}`.toLowerCase().includes(q)) continue
      out.push({
        nodeKey: `profile:${prof.id}`,
        label: prof.name,
        subtitle: prof.baseUrl.replace(/^https?:\/\//, '').replace(/\/+$/, ''),
        isLocal: false,
        status: 'offline',
        profileId: prof.id,
        sessions: [],
      })
    }
  }

  return out
}

/**
 * Extract ordered panel descriptors for a Tab (Window) so the sidebar can render
 * stacked overlapping multi-panel icons (Terminal / Agent / File / Browser) with
 * dynamic focus/hover z-order.
 */
export function describeWindowPanels(
  win: WindowView,
  blockMeta: Record<string, BlockRuntimeMeta>,
  providerByBlockId?: Map<string, string>,
): TabPanelDescriptor[] {
  const byId = new Map<string, { block: BlockView; isFloating: boolean }>()
  for (const layer of win.layers) {
    for (const b of layer.blocks) {
      byId.set(b.block_id, { block: b, isFloating: layer.kind === 'floating' })
    }
  }
  const orderedIds = getWindowBlockIds(win)
  const seen = new Set<string>()
  const descriptors: TabPanelDescriptor[] = []

  for (const bid of orderedIds) {
    if (seen.has(bid)) continue
    seen.add(bid)
    const entry = byId.get(bid)
    if (!entry) continue
    const { block, isFloating } = entry
    const kind = resolvePanelKind(block)
    const meta = blockMeta[bid]
    const program =
      kind === 'terminal'
        ? meta?.primaryStatus?.effective_app ||
          meta?.primaryStatus?.app ||
          providerByBlockId?.get(bid) ||
          'shell'
        : kind
    const label =
      kind === 'file'
        ? block.label || (typeof block.panel_config?.path === 'string' ? block.panel_config.path : 'Files')
        : kind === 'browser'
          ? block.label || (typeof block.panel_config?.url === 'string' ? block.panel_config.url : 'Browser')
          : meta?.title?.trim() || block.label?.trim() || bid.slice(0, 12)
    descriptors.push({
      blockId: bid,
      kind,
      flavor: block.flavor || canonicalPanelFlavor(kind),
      program,
      label,
      focused: win.focused_block_id === bid,
      isFloating,
      activityState: meta?.activityState ?? 'idle',
    })
  }
  return descriptors
}
