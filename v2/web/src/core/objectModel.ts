// Pure Client-Side v2.1 Object Model Store & Terminal Metadata Projection.
// Hierarchy: Session -> Window -> Layer (tiled + floating) -> Pane -> Block + FocusHistory + UndoClose.

import {
  isTerminalCreator,
  type BlockEventPayload,
  type BlockListing,
  type BlockView,
  type BootstrapResponse,
  type ControlEvent,
  type DesktopNotificationPayload,
  type HostEntry,
  type LastExitPayload,
  type LayerView,
  type ProgramStatusRecord,
  type ProgramStatusStateKind,
  type ProgressReportPayload,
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
