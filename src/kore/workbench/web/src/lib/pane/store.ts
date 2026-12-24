import { useSyncExternalStore } from 'react'
import { kBlockKill, type LayoutSyncPayload } from '@/lib/api'
import type { ServerLayoutTree, ServerSplitNode } from '@/lib/contracts.generated'
import { keybindingsStore } from '@/lib/keybindings'
import {
  buildNodes,
  effectiveSessionProvider,
  emptyLabels,
  nodeName as nodeNameOf,
  sessName,
  stripPrefix,
  type NodeView,
} from '@/lib/kore'
import { normalizeProjectPath } from '@/lib/projects'
import { kws } from '@/lib/term/kws'
import { onThemeIdChange, themeIdGet, themeIdSet } from '@/lib/term/settings'
import { broadcastTerminalSettings } from '@/lib/term/terminal'
import { normUrl } from '@/lib/wm/web'
import type { Labels, Roster, Session } from '@/lib/types'
import {
  findTerminalSessionMatch,
  patchBlockConfig as patchBlockConfigPure,
  reconcileSessionView as reconcileSessionViewPure,
  removeSessionFromPaneState as removeSessionFromPaneStatePure,
  type V21FocusSnapshot,
  type V21SessionView,
} from '@/lib/v21-layout-bridge'
import type { V21LayoutDriver } from '@/lib/v21-layout-driver'
import {
  balanceSplitTree,
  collectGroupIds,
  computeGroupRects,
  hasGroup,
  insertGroupSplit,
  listGroupIds,
  removeGroupFromTree,
  updateSplitRatio,
} from './tree'
import type {
  ChromeVisibility,
  DockPosition,
  DropZone,
  FillProgramColorsMode,
  FloatingCorner,
  FloatingPaneItem,
  LayoutDensity,
  MainShellMode,
  NewPaneTab,
  PaneSplitNode,
  PaneState,
  PaneTab,
  SplitDir,
  SplitPlace,
  TabGroup,
  TerminalPaneTab,
  Workspace,
  WorkspaceLayout,
} from './types'

const STORAGE_KEY = 'kore.workbench.v2'
const LEGACY_STORAGE_KEY = 'kore.workbench.v1'

const DEFAULT_LEFT_WIDTH = 264
const MIN_LEFT_WIDTH = 228
const MAX_LEFT_WIDTH = 440

let seq = 2
let version = 0
const listeners = new Set<() => void>()
// Short-lived protection for freshly spawned sessions so an in-flight stale roster response
// doesn't immediately prune the pane before the next cluster scan includes it.
const protectedSessions = new Map<string, number>()
// Most recent live session keys seen by `syncRoster`, used to protect newly synced remote/CLI tabs
// until the next cluster scan includes them without delaying subsequent `kore kill` pruning.
const lastRosterSessionKeys = new Set<string>()
// Origin workspace/group slot for detached floating panes so `syncRoster` preserves 1-pane dock slots.
const floatingOriginWorkspaces = new Map<string, { workspaceId: string; groupId: string }>()
// Undo-Close protection for soft-closed ephemeral native-pty sessions so closing the pane
// does not immediately send `stop` while PtyDaemon holds the PTY alive for ⌘⇧T revival.
const undoProtectedSessions = new Map<string, number>()

function pruneExpiredUndoProtected(now = Date.now()): void {
  for (const [k, exp] of undoProtectedSessions) {
    if (exp <= now) undoProtectedSessions.delete(k)
  }
}

// Browser-style focus navigation history stack (⌥⌘[ / ⌥⌘])
interface FocusHistEntry {
  workspaceId: string
  groupId: string
}
const focusHistory: FocusHistEntry[] = []
let focusHistoryIdx = -1
let suppressHistoryPush = false

// Server /api/v2/layout & /api/v2/layout/tree sync state
let layoutRevision = 0
let serverLayoutTreeRevision = 0
let layoutSyncTimer: ReturnType<typeof setTimeout> | null = null
let v21Driver: V21LayoutDriver | null = null

function activeV21SessionId(): string | undefined {
  return state.workspaces[state.activeWorkspaceId]?.v21SessionId
}

function groupActiveTab(
  groups: Record<string, TabGroup>,
  tabs: Record<string, PaneTab>,
  groupId: string | null | undefined,
): PaneTab | null {
  if (!groupId) return null
  const g = groups[groupId]
  if (!g) return null
  const tid = g.activeTabId || g.tabIds[0]
  return tid ? tabs[tid] ?? null : null
}

function firstTabInSubtree(
  node: PaneSplitNode,
  groups: Record<string, TabGroup>,
  tabs: Record<string, PaneTab>,
): PaneTab | null {
  if (node.type === 'group') return groupActiveTab(groups, tabs, node.groupId)
  return firstTabInSubtree(node.a, groups, tabs) ?? firstTabInSubtree(node.b, groups, tabs)
}

function findSiblingSplitForGroup(
  node: PaneSplitNode,
  targetGroupId: string,
  groups: Record<string, TabGroup>,
  tabs: Record<string, PaneTab>,
): { anchorTab: PaneTab; dir: SplitDir; place: SplitPlace; ratio: number } | null {
  if (node.type === 'group') return null
  if (node.a.type === 'group' && node.a.groupId === targetGroupId) {
    const anchorTab = firstTabInSubtree(node.b, groups, tabs)
    return anchorTab ? { anchorTab, dir: node.dir, place: 'before', ratio: node.ratio } : null
  }
  if (node.b.type === 'group' && node.b.groupId === targetGroupId) {
    const anchorTab = firstTabInSubtree(node.a, groups, tabs)
    return anchorTab ? { anchorTab, dir: node.dir, place: 'after', ratio: node.ratio } : null
  }
  return (
    findSiblingSplitForGroup(node.a, targetGroupId, groups, tabs) ??
    findSiblingSplitForGroup(node.b, targetGroupId, groups, tabs)
  )
}

// Debounced localStorage persistence for high-frequency drag/resize (zero 20x sync writes during drags)
const PERSIST_DEBOUNCE_MS = 250
let persistTimer: ReturnType<typeof setTimeout> | null = null
let persistDirty = false

// Strict floating pane z-index band (31..38): ALWAYS strictly below z-40 Activity/QuickTerminal & z-50 CommandPalette/Dialogs
const FLOAT_Z_MIN = 31
const FLOAT_Z_MAX = 38
const FLOAT_MARGIN = 8

const VALID_DOCKS = new Set<DockPosition>(['left', 'right', 'top', 'bottom'])
const VALID_VIS = new Set<ChromeVisibility>(['always', 'hover', 'hidden'])
const VALID_DENSITY = new Set<LayoutDensity>(['comfortable', 'compact'])
const VALID_FILL = new Set<FillProgramColorsMode>(['off', 'auto', 'always'])
const VALID_CORNERS = new Set<FloatingCorner>([
  'top-left',
  'top-right',
  'bottom-left',
  'bottom-right',
])

function recordFocusHistory(workspaceId: string, groupId: string): void {
  if (suppressHistoryPush || !workspaceId || !groupId) return
  const cur = focusHistoryIdx >= 0 ? focusHistory[focusHistoryIdx] : null
  if (cur && cur.workspaceId === workspaceId && cur.groupId === groupId) return
  focusHistory.splice(focusHistoryIdx + 1)
  focusHistory.push({ workspaceId, groupId })
  if (focusHistory.length > 60) {
    focusHistory.shift()
  }
  focusHistoryIdx = focusHistory.length - 1
}

function findAncestorSplitForGroup(
  node: PaneSplitNode,
  groupId: string,
  wantDir?: SplitDir,
): { splitId: string; ratio: number; inFirstBranch: boolean; dir: SplitDir } | null {
  if (node.type === 'group') return null
  const inA = hasGroup(node.a, groupId)
  const inB = !inA && hasGroup(node.b, groupId)
  if (!inA && !inB) return null
  const deeper = findAncestorSplitForGroup(inA ? node.a : node.b, groupId, wantDir)
  if (deeper) return deeper
  if (!wantDir || node.dir === wantDir) {
    return { splitId: node.id, ratio: node.ratio, inFirstBranch: inA, dir: node.dir }
  }
  return null
}

function swapGroupsInTree(
  node: PaneSplitNode,
  groupIdA: string,
  groupIdB: string,
): PaneSplitNode {
  if (node.type === 'group') {
    if (node.groupId === groupIdA) return { type: 'group', groupId: groupIdB }
    if (node.groupId === groupIdB) return { type: 'group', groupId: groupIdA }
    return node
  }
  const nextA = swapGroupsInTree(node.a, groupIdA, groupIdB)
  const nextB = swapGroupsInTree(node.b, groupIdA, groupIdB)
  if (nextA === node.a && nextB === node.b) return node
  return { ...node, a: nextA, b: nextB }
}

function insertGroupSplitWithRatio(
  root: PaneSplitNode,
  targetGroupId: string,
  dir: SplitDir,
  place: SplitPlace,
  newGroupId: string,
  splitId: string,
  ratio = 0.5,
  manualRatio?: boolean,
): PaneSplitNode | null {
  if (root.type === 'group') {
    if (root.groupId !== targetGroupId) return null
    const existing: PaneSplitNode = { type: 'group', groupId: root.groupId }
    const added: PaneSplitNode = { type: 'group', groupId: newGroupId }
    const normalizedRatio =
      typeof ratio === 'number' && Number.isFinite(ratio)
        ? ratio > 1 && ratio <= 100
          ? ratio / 100
          : ratio
        : 0.5
    const clampedNewShare = Math.max(0.08, Math.min(0.92, normalizedRatio))
    const splitRatio = place === 'before' ? clampedNewShare : 1 - clampedNewShare
    return {
      type: 'split',
      id: splitId,
      dir,
      ratio: splitRatio,
      ...(manualRatio ? { manualRatio: true } : {}),
      a: place === 'before' ? added : existing,
      b: place === 'before' ? existing : added,
    }
  }
  const nextA = insertGroupSplitWithRatio(
    root.a,
    targetGroupId,
    dir,
    place,
    newGroupId,
    splitId,
    ratio,
    manualRatio,
  )
  if (nextA) return { ...root, a: nextA }
  const nextB = insertGroupSplitWithRatio(
    root.b,
    targetGroupId,
    dir,
    place,
    newGroupId,
    splitId,
    ratio,
    manualRatio,
  )
  if (nextB) return { ...root, b: nextB }
  return null
}

function viewportBounds(): { vw: number; vh: number } {
  if (typeof window === 'undefined') return { vw: 1280, vh: 800 }
  return {
    vw: Math.max(320, window.innerWidth || 1280),
    vh: Math.max(240, window.innerHeight || 800),
  }
}

export function clampFloatingRect(rect: { x: number; y: number; w: number; h: number }): {
  x: number
  y: number
  w: number
  h: number
} {
  const { vw, vh } = viewportBounds()
  const maxW = Math.max(240, vw - FLOAT_MARGIN * 2)
  const maxH = Math.max(180, vh - FLOAT_MARGIN * 2)
  const minW = Math.min(300, maxW)
  const minH = Math.min(200, maxH)
  const w = Math.max(minW, Math.min(maxW, Math.round(rect.w)))
  const h = Math.max(minH, Math.min(maxH, Math.round(rect.h)))
  const maxX = Math.max(FLOAT_MARGIN, vw - w - FLOAT_MARGIN)
  const maxY = Math.max(FLOAT_MARGIN, vh - h - FLOAT_MARGIN)
  const x = Math.max(FLOAT_MARGIN, Math.min(maxX, Math.round(rect.x)))
  const y = Math.max(FLOAT_MARGIN, Math.min(maxY, Math.round(rect.y)))
  return { x, y, w, h }
}

function defaultFloatingRect(existingCount: number): { x: number; y: number; w: number; h: number } {
  const { vw, vh } = viewportBounds()
  const offset = (existingCount % 5) * 24
  const maxW = Math.max(240, vw - FLOAT_MARGIN * 2)
  const maxH = Math.max(180, vh - FLOAT_MARGIN * 2)
  const targetW = Math.min(720, Math.max(Math.min(420, maxW), Math.round(vw * 0.48)))
  const targetH = Math.min(500, Math.max(Math.min(300, maxH), Math.round(vh * 0.54)))
  const w = Math.min(maxW, targetW)
  const h = Math.min(maxH, targetH)
  const rawX = Math.round((vw - w) / 2) + offset
  const rawY = Math.round((vh - h) / 2) + offset
  return clampFloatingRect({ x: rawX, y: rawY, w, h })
}

/** Renormalize floating pane z-indexes strictly inside 31..38 (never exceeding z-40 overlays or z-50 modals). */
function normalizeFloatingZIndexes(panes: FloatingPaneItem[], frontId?: string): FloatingPaneItem[] {
  if (panes.length === 0) return panes
  const order = panes
    .map((p, idx) => ({ id: p.id, z: Number.isFinite(p.zIndex) ? p.zIndex : FLOAT_Z_MIN, idx }))
    .sort((a, b) => {
      if (frontId && a.id === frontId) return 1
      if (frontId && b.id === frontId) return -1
      return a.z - b.z || a.idx - b.idx
    })
  const rankById = new Map<string, number>()
  const span = FLOAT_Z_MAX - FLOAT_Z_MIN
  const total = order.length
  order.forEach((entry, rank) => {
    const z =
      total <= span + 1
        ? FLOAT_Z_MIN + rank
        : FLOAT_Z_MIN + Math.round((rank / Math.max(1, total - 1)) * span)
    rankById.set(entry.id, Math.max(FLOAT_Z_MIN, Math.min(FLOAT_Z_MAX, z)))
  })
  return panes.map((p) => {
    const nextZ = rankById.get(p.id) ?? FLOAT_Z_MIN
    return p.zIndex === nextZ ? p : { ...p, zIndex: nextZ }
  })
}

function sanitizeFloatingPanes(raw: unknown, bump: (id: string) => void): FloatingPaneItem[] {
  if (!Array.isArray(raw)) return []
  const out: FloatingPaneItem[] = []
  for (const item of raw) {
    if (!item || typeof item !== 'object' || Array.isArray(item)) continue
    const r = item as Record<string, unknown>
    const tab = sanitizeTab(r.tab)
    if (!tab || typeof r.id !== 'string' || !r.id) continue
    bump(r.id)
    bump(tab.id)
    const rect = clampFloatingRect({
      x: typeof r.x === 'number' && Number.isFinite(r.x) ? r.x : 80,
      y: typeof r.y === 'number' && Number.isFinite(r.y) ? r.y : 72,
      w: typeof r.w === 'number' && Number.isFinite(r.w) ? r.w : 620,
      h: typeof r.h === 'number' && Number.isFinite(r.h) ? r.h : 420,
    })
    out.push({
      id: r.id,
      tab,
      ...(typeof r.v21LayerId === 'string' && r.v21LayerId ? { v21LayerId: r.v21LayerId } : {}),
      ...(typeof r.v21SessionId === 'string' && r.v21SessionId ? { v21SessionId: r.v21SessionId } : {}),
      ...rect,
      minimized: r.minimized === true,
      corner: VALID_CORNERS.has(r.corner as FloatingCorner)
        ? (r.corner as FloatingCorner)
        : 'bottom-right',
      zIndex: typeof r.zIndex === 'number' && Number.isFinite(r.zIndex) ? r.zIndex : FLOAT_Z_MIN + out.length,
    })
  }
  return normalizeFloatingZIndexes(out)
}

function uid(prefix: string): string {
  return prefix + seq++
}

function clamp(n: number, lo: number, hi: number): number {
  return Math.max(lo, Math.min(hi, Math.round(n)))
}

function baseName(p: string): string {
  const t = String(p || '').replace(/\/+$/, '')
  return t.slice(t.lastIndexOf('/') + 1) || '/'
}

function hostOf(u?: string): string {
  if (!u) return ''
  try {
    return new URL(u).host
  } catch {
    return ''
  }
}

function createEmptyLayout(): WorkspaceLayout {
  const groupId = uid('g')
  return {
    root: { type: 'group', groupId },
    groups: { [groupId]: { id: groupId, tabIds: [], activeTabId: null } },
    tabs: {},
    focusedGroupId: groupId,
    zoomedGroupId: null,
  }
}

function createEmptyWorkspace(node_ip = '', cwd = '~', title?: string): Workspace {
  const now = Date.now()
  return {
    id: uid('ws'),
    title,
    node_ip,
    cwd: normalizeProjectPath(cwd),
    layout: createEmptyLayout(),
    createdAt: now,
    updatedAt: now,
  }
}

function createInitialState(): PaneState {
  const ws = createEmptyWorkspace()
  return {
    ...ws.layout,
    workspaces: { [ws.id]: ws },
    workspaceOrder: [ws.id],
    activeWorkspaceId: ws.id,
    dismissedSessions: [],
    mainMode: 'workbench',
    leftOpen: true,
    leftWidth: DEFAULT_LEFT_WIDTH,
    dockPosition: 'left',
    chromeVisibility: 'always',
    paneHeaderVisibility: 'always',
    density: 'comfortable',
    autoBalance: true,
    fillProgramColors: 'auto',
    fillIncludeHeader: false,
    floatingPanes: [],
    pausedHosts: [],
  }
}

function sanitizeTab(raw: unknown): PaneTab | null {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return null
  const r = raw as Record<string, unknown>
  if (typeof r.id !== 'string' || !r.id) return null
  const blockId = typeof r.blockId === 'string' && r.blockId ? r.blockId : undefined
  switch (r.kind) {
    // Legacy v0.8.1 'chat' tabs transparently upgrade to native-pty 'terminal' tabs
    case 'chat':
    case 'terminal':
      if (typeof r.node_ip !== 'string' || typeof r.name !== 'string') return null
      return {
        id: r.id,
        kind: 'terminal',
        ...(blockId ? { blockId } : {}),
        node_ip: r.node_ip,
        name: r.name,
        label: typeof r.label === 'string' ? r.label : undefined,
        node: typeof r.node === 'string' ? r.node : undefined,
        provider: typeof r.provider === 'string' ? r.provider : undefined,
        runtime: typeof r.runtime === 'string' ? r.runtime : 'native-pty',
        writable: r.writable !== false,
        window: typeof r.window === 'number' ? r.window : undefined,
        pane: typeof r.pane === 'number' ? r.pane : undefined,
        ephemeral: r.ephemeral === true ? true : undefined,
        cwd: typeof r.cwd === 'string' ? r.cwd : undefined,
      }
    case 'browser':
      return {
        id: r.id,
        kind: 'browser',
        ...(blockId ? { blockId } : {}),
        url: typeof r.url === 'string' ? r.url : '',
        title: typeof r.title === 'string' ? r.title : undefined,
      }
    case 'files':
      if (typeof r.node_ip !== 'string' || typeof r.root !== 'string') return null
      return {
        id: r.id,
        kind: 'files',
        ...(blockId ? { blockId } : {}),
        node_ip: r.node_ip,
        root: r.root,
        path: typeof r.path === 'string' ? r.path : r.root,
        nodeName: typeof r.nodeName === 'string' ? r.nodeName : undefined,
        selectedFile: typeof r.selectedFile === 'string' ? r.selectedFile : undefined,
      }
    case 'overview':
      return { id: r.id, kind: 'overview' }
    default:
      return null
  }
}

function cleanSplitNode(
  raw: unknown,
  rawGroups: Record<string, unknown>,
  seenGroups: Set<string>,
  splitIds: Set<string>,
): PaneSplitNode | null {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return null
  const r = raw as Record<string, unknown>
  if (r.type === 'group') {
    if (typeof r.groupId !== 'string' || !r.groupId) return null
    if (!rawGroups[r.groupId] || seenGroups.has(r.groupId)) return null
    seenGroups.add(r.groupId)
    return { type: 'group', groupId: r.groupId }
  }
  if (r.type === 'split' && (r.dir === 'row' || r.dir === 'col')) {
    const a = cleanSplitNode(r.a, rawGroups, seenGroups, splitIds)
    const b = cleanSplitNode(r.b, rawGroups, seenGroups, splitIds)
    if (a && b) {
      const id = typeof r.id === 'string' && r.id && !splitIds.has(r.id) ? r.id : uid('s')
      splitIds.add(id)
      const ratio = typeof r.ratio === 'number' && r.ratio > 0.05 && r.ratio < 0.95 ? r.ratio : 0.5
      const manualRatio = r.manualRatio === true ? true : undefined
      return { type: 'split', id, dir: r.dir, ratio, ...(manualRatio ? { manualRatio } : {}), a, b }
    }
    return a || b
  }
  return null
}

function sanitizeLayout(raw: unknown, bump: (id: string) => void): WorkspaceLayout | null {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return null
  const d = raw as Record<string, unknown>
  const rawGroups =
    d.groups && typeof d.groups === 'object' && !Array.isArray(d.groups)
      ? (d.groups as Record<string, unknown>)
      : {}
  const rawTabs =
    d.tabs && typeof d.tabs === 'object' && !Array.isArray(d.tabs)
      ? (d.tabs as Record<string, unknown>)
      : {}

  const seenGroups = new Set<string>()
  const splitIds = new Set<string>()
  const root = cleanSplitNode(d.root, rawGroups, seenGroups, splitIds)
  if (!root || seenGroups.size === 0) return null

  const tabs: Record<string, PaneTab> = {}
  const groups: Record<string, TabGroup> = {}
  const claimedTabs = new Set<string>()

  for (const gid of seenGroups) {
    bump(gid)
    const rg = rawGroups[gid] as Record<string, unknown> | undefined
    const rawTabIds = Array.isArray(rg?.tabIds) ? rg.tabIds : []
    const rawActiveId = typeof rg?.activeTabId === 'string' ? rg.activeTabId : null

    // Workspace-first single-slot pane model: keep only the active valid tab per pane.
    let kept: PaneTab | null = null
    if (rawActiveId && !claimedTabs.has(rawActiveId)) {
      kept = sanitizeTab(rawTabs[rawActiveId])
    }
    if (!kept) {
      for (const tid of rawTabIds) {
        if (typeof tid !== 'string' || claimedTabs.has(tid)) continue
        const clean = sanitizeTab(rawTabs[tid])
        if (clean) {
          kept = clean
          break
        }
      }
    }
    if (kept) {
      claimedTabs.add(kept.id)
      bump(kept.id)
      tabs[kept.id] = kept
      groups[gid] = { id: gid, tabIds: [kept.id], activeTabId: kept.id }
    } else {
      groups[gid] = { id: gid, tabIds: [], activeTabId: null }
    }
  }
  for (const sid of splitIds) bump(sid)

  const groupList = listGroupIds(root)
  const focusedGroupId =
    typeof d.focusedGroupId === 'string' && groups[d.focusedGroupId]
      ? d.focusedGroupId
      : groupList[0]
  const zoomedGroupId =
    typeof d.zoomedGroupId === 'string' && groups[d.zoomedGroupId] && groupList.length > 1
      ? d.zoomedGroupId
      : null

  return {
    root,
    groups,
    tabs,
    focusedGroupId,
    zoomedGroupId,
  }
}

function sanitizeWorkspacesPayload(
  rawWorkspaces: unknown,
  rawOrderInput: unknown,
  rawActiveId: unknown,
  bump: (id: string) => void,
): {
  workspaces: Record<string, Workspace>
  workspaceOrder: string[]
  activeWorkspaceId: string
} | null {
  if (!rawWorkspaces || typeof rawWorkspaces !== 'object' || Array.isArray(rawWorkspaces)) {
    return null
  }
  const rawWs = rawWorkspaces as Record<string, unknown>
  const workspaces: Record<string, Workspace> = {}
  const workspaceOrder: string[] = []
  const rawOrder = Array.isArray(rawOrderInput) ? rawOrderInput : Object.keys(rawWs)
  for (const wid of rawOrder) {
    if (typeof wid !== 'string' || !wid || workspaces[wid]) continue
    const w = rawWs[wid] as Record<string, unknown> | undefined
    if (!w || typeof w !== 'object' || Array.isArray(w)) continue
    const layout = sanitizeLayout(w.layout, bump)
    if (!layout) continue
    bump(wid)
    workspaces[wid] = {
      id: wid,
      title: typeof w.title === 'string' && w.title.trim() ? w.title.trim() : undefined,
      ...(typeof w.v21SessionId === 'string' && w.v21SessionId ? { v21SessionId: w.v21SessionId } : {}),
      ...(typeof w.v21WindowId === 'string' && w.v21WindowId ? { v21WindowId: w.v21WindowId } : {}),
      node_ip: typeof w.node_ip === 'string' ? w.node_ip : '',
      cwd: normalizeProjectPath(typeof w.cwd === 'string' ? w.cwd : '~'),
      pinned: w.pinned === true ? true : undefined,
      layout,
      createdAt: typeof w.createdAt === 'number' ? w.createdAt : Date.now(),
      updatedAt: typeof w.updatedAt === 'number' ? w.updatedAt : Date.now(),
    }
    workspaceOrder.push(wid)
  }
  if (workspaceOrder.length === 0) return null
  const activeWorkspaceId =
    typeof rawActiveId === 'string' && workspaces[rawActiveId] ? rawActiveId : workspaceOrder[0]
  return { workspaces, workspaceOrder, activeWorkspaceId }
}

function restoreState(): PaneState {
  let maxNum = 1
  const bump = (id: string) => {
    const m = /(\d+)$/.exec(id)
    if (m) {
      const n = parseInt(m[1], 10)
      if (n > maxNum) maxNum = n
    }
  }

  try {
    const rawStr = localStorage.getItem(STORAGE_KEY)
    if (rawStr) {
      const d = JSON.parse(rawStr) as Record<string, unknown>
      if (d && typeof d === 'object' && !Array.isArray(d)) {
        const hydrated = sanitizeWorkspacesPayload(
          d.workspaces,
          d.workspaceOrder,
          d.activeWorkspaceId,
          bump,
        )
        seq = maxNum + 1
        if (hydrated) {
          const { workspaces, workspaceOrder, activeWorkspaceId: activeId } = hydrated
          const active = workspaces[activeId]
          const mainMode: MainShellMode = d.mainMode === 'overview' ? 'overview' : 'workbench'
          return {
            ...active.layout,
            workspaces,
            workspaceOrder,
            activeWorkspaceId: activeId,
            dismissedSessions: Array.isArray(d.dismissedSessions)
              ? d.dismissedSessions.filter((x): x is string => typeof x === 'string')
              : [],
            mainMode,
            leftOpen: typeof d.leftOpen === 'boolean' ? d.leftOpen : true,
            leftWidth:
              typeof d.leftWidth === 'number' && Number.isFinite(d.leftWidth)
                ? clamp(d.leftWidth, MIN_LEFT_WIDTH, MAX_LEFT_WIDTH)
                : DEFAULT_LEFT_WIDTH,
            dockPosition: VALID_DOCKS.has(d.dockPosition as DockPosition)
              ? (d.dockPosition as DockPosition)
              : 'left',
            chromeVisibility: VALID_VIS.has(d.chromeVisibility as ChromeVisibility)
              ? (d.chromeVisibility as ChromeVisibility)
              : 'always',
            paneHeaderVisibility: VALID_VIS.has(d.paneHeaderVisibility as ChromeVisibility)
              ? (d.paneHeaderVisibility as ChromeVisibility)
              : 'always',
            density: VALID_DENSITY.has(d.density as LayoutDensity)
              ? (d.density as LayoutDensity)
              : 'comfortable',
            autoBalance: typeof d.autoBalance === 'boolean' ? d.autoBalance : true,
            fillProgramColors: VALID_FILL.has(d.fillProgramColors as FillProgramColorsMode)
              ? (d.fillProgramColors as FillProgramColorsMode)
              : 'auto',
            fillIncludeHeader: d.fillIncludeHeader === true,
            floatingPanes: sanitizeFloatingPanes(d.floatingPanes, bump),
            pausedHosts: Array.isArray(d.pausedHosts)
              ? d.pausedHosts.filter((x): x is string => typeof x === 'string')
              : [],
          }
        }
      }
    }

    // One-time migration from legacy v1 single-tree state into one initial workspace
    const legacyStr = localStorage.getItem(LEGACY_STORAGE_KEY)
    if (legacyStr) {
      const d = JSON.parse(legacyStr) as Record<string, unknown>
      const layout = sanitizeLayout(d, bump)
      seq = maxNum + 1
      if (layout && Object.keys(layout.tabs).length > 0) {
        const firstTab = Object.values(layout.tabs).find(
          (t) => t.kind === 'terminal' || t.kind === 'files',
        )
        const node_ip = firstTab && 'node_ip' in firstTab ? firstTab.node_ip : ''
        const cwd =
          firstTab && firstTab.kind === 'terminal'
            ? firstTab.cwd || '~'
            : firstTab && firstTab.kind === 'files'
              ? firstTab.path
              : '~'
        const ws: Workspace = {
          id: uid('ws'),
          node_ip,
          cwd: normalizeProjectPath(cwd),
          layout,
          createdAt: Date.now(),
          updatedAt: Date.now(),
        }
        return {
          ...layout,
          workspaces: { [ws.id]: ws },
          workspaceOrder: [ws.id],
          activeWorkspaceId: ws.id,
          dismissedSessions: [],
          mainMode: d.mainMode === 'overview' ? 'overview' : 'workbench',
          leftOpen: typeof d.leftOpen === 'boolean' ? d.leftOpen : true,
          leftWidth:
            typeof d.leftWidth === 'number' && Number.isFinite(d.leftWidth)
              ? clamp(d.leftWidth, MIN_LEFT_WIDTH, MAX_LEFT_WIDTH)
              : DEFAULT_LEFT_WIDTH,
          dockPosition: 'left',
          chromeVisibility: 'always',
          paneHeaderVisibility: 'always',
          density: 'comfortable',
          autoBalance: true,
          fillProgramColors: 'auto',
          fillIncludeHeader: false,
          floatingPanes: [],
          pausedHosts: [],
        }
      }
    }
  } catch {
    /* fall through to fresh initial state */
  }
  seq = Math.max(seq, maxNum + 1)
  return createInitialState()
}

let state: PaneState = restoreState()

function writeStateNow(): void {
  if (persistTimer) {
    clearTimeout(persistTimer)
    persistTimer = null
  }
  persistDirty = false
  try {
    localStorage.setItem(STORAGE_KEY, JSON.stringify(state))
  } catch {
    /* ignore storage quota / private mode errors */
  }
}

function flushPendingPersist(): void {
  v21Driver?.flush()
  if (!persistDirty && !persistTimer) return
  writeStateNow()
}

function save(opts?: { skipServerSync?: boolean; deferPersist?: boolean }) {
  if (opts?.deferPersist) {
    persistDirty = true
    if (persistTimer) clearTimeout(persistTimer)
    persistTimer = setTimeout(() => {
      persistTimer = null
      if (persistDirty) writeStateNow()
    }, PERSIST_DEBOUNCE_MS)
  } else {
    writeStateNow()
  }
}

// Theme & keybinding overrides stay local to browser preferences (decoupled from v2.1 layout topology).
void keybindingsStore
void onThemeIdChange

function projectWorkspace(next: PaneState, wsId: string): PaneState {
  const ws = next.workspaces[wsId]
  if (!ws) return next
  return {
    ...next,
    ...ws.layout,
    activeWorkspaceId: wsId,
  }
}

function commit(
  next: PaneState,
  opts?: { skipSyncActive?: boolean; skipServerSync?: boolean; deferPersist?: boolean },
) {
  const prevWs = state.activeWorkspaceId
  const prevGroup = state.focusedGroupId
  let final = next
  if (!opts?.skipSyncActive) {
    const activeWs = final.workspaces[final.activeWorkspaceId]
    if (activeWs) {
      const syncedLayout: WorkspaceLayout = {
        root: final.root,
        groups: final.groups,
        tabs: final.tabs,
        focusedGroupId: final.focusedGroupId,
        zoomedGroupId: final.zoomedGroupId,
      }
      // Keep workspace project metadata fresh from its first session/files pane if unset
      let nextNodeIp = activeWs.node_ip
      let nextCwd = activeWs.cwd
      if (!nextNodeIp) {
        const first = Object.values(syncedLayout.tabs).find(
          (t) => t.kind === 'terminal' || t.kind === 'files',
        )
        if (first && 'node_ip' in first) nextNodeIp = first.node_ip
      }
      if (!nextCwd || nextCwd === '~') {
        const first = Object.values(syncedLayout.tabs).find(
          (t) =>
            (t.kind === 'terminal' && t.cwd && t.cwd !== '~') ||
            (t.kind === 'files' && t.path),
        )
        if (first && first.kind === 'terminal' && first.cwd) {
          nextCwd = normalizeProjectPath(first.cwd)
        } else if (first && first.kind === 'files' && first.path) {
          nextCwd = normalizeProjectPath(first.path)
        }
      }
      final = {
        ...final,
        workspaces: {
          ...final.workspaces,
          [activeWs.id]: {
            ...activeWs,
            node_ip: nextNodeIp,
            cwd: nextCwd,
            layout: syncedLayout,
            updatedAt: Date.now(),
          },
        },
      }
    }
  }
  if (
    final.activeWorkspaceId &&
    final.focusedGroupId &&
    (final.activeWorkspaceId !== prevWs || final.focusedGroupId !== prevGroup || focusHistory.length === 0)
  ) {
    recordFocusHistory(final.activeWorkspaceId, final.focusedGroupId)
  }
  state = final
  version++
  save({ skipServerSync: opts?.skipServerSync, deferPersist: opts?.deferPersist })
  for (const fn of listeners) fn()
}

function subscribe(fn: () => void): () => void {
  listeners.add(fn)
  return () => {
    listeners.delete(fn)
  }
}

function resolveGroupId(s: PaneState, requested?: string): string {
  if (requested && s.groups[requested] && hasGroup(s.root, requested)) return requested
  if (s.groups[s.focusedGroupId] && hasGroup(s.root, s.focusedGroupId)) return s.focusedGroupId
  const ids = listGroupIds(s.root)
  return ids[0] || Object.keys(s.groups)[0]
}

function normalizeZoom(root: PaneSplitNode, zoomed: string | null): string | null {
  if (!zoomed) return null
  const ids = listGroupIds(root)
  return ids.length > 1 && ids.includes(zoomed) ? zoomed : null
}

function matchesTab(existing: PaneTab, spec: NewPaneTab): boolean {
  if (
    existing.kind === spec.kind &&
    'blockId' in existing &&
    'blockId' in spec &&
    existing.blockId &&
    spec.blockId &&
    existing.blockId === spec.blockId
  ) {
    return true
  }
  if (spec.kind === 'terminal' && existing.kind === 'terminal') {
    return existing.node_ip === spec.node_ip && existing.name === spec.name
  }
  if (existing.kind !== spec.kind) return false
  switch (spec.kind) {
    case 'terminal':
      return false
    case 'overview':
      return true
    case 'browser':
      return existing.kind === 'browser' && !!spec.url && existing.url === spec.url
    case 'files':
      return (
        existing.kind === 'files' &&
        existing.node_ip === spec.node_ip &&
        existing.root === spec.root &&
        existing.path === spec.path &&
        (existing.selectedFile || '') === (spec.selectedFile || '')
      )
  }
}

function findHitInLayout(
  layout: WorkspaceLayout,
  spec: NewPaneTab,
): { groupId: string; tabId: string } | null {
  for (const gid of listGroupIds(layout.root)) {
    const g = layout.groups[gid]
    if (!g) continue
    for (const tid of g.tabIds) {
      const t = layout.tabs[tid]
      if (t && matchesTab(t, spec)) return { groupId: gid, tabId: tid }
    }
  }
  return null
}

function collectAllOpenSessionKeys(
  workspaces: Record<string, Workspace>,
  overrideActiveId?: string,
  overrideActiveTabs?: Record<string, PaneTab>,
  floatingPanes: FloatingPaneItem[] = state.floatingPanes,
): Set<string> {
  const out = new Set<string>()
  for (const ws of Object.values(workspaces)) {
    const tabs = ws.id === overrideActiveId && overrideActiveTabs ? overrideActiveTabs : ws.layout.tabs
    for (const t of Object.values(tabs)) {
      if (t.kind === 'terminal') {
        out.add(`${t.node_ip}/${t.name}`)
      }
    }
  }
  for (const flt of floatingPanes) {
    if (flt.tab.kind === 'terminal') {
      out.add(`${flt.tab.node_ip}/${flt.tab.name}`)
    }
  }
  return out
}

function computeNextDismissedSessions(
  removed: PaneTab[],
  currentDismissed: string[],
  workspaces: Record<string, Workspace>,
  floatingPanes: FloatingPaneItem[],
  overrideActiveId?: string,
  overrideActiveTabs?: Record<string, PaneTab>,
): string[] {
  if (removed.length === 0) return currentDismissed
  const stillOpen = collectAllOpenSessionKeys(
    workspaces,
    overrideActiveId,
    overrideActiveTabs,
    floatingPanes,
  )
  const dismissed = new Set(currentDismissed)
  let changed = false
  for (const t of removed) {
    if (t.kind === 'terminal' && !t.ephemeral) {
      const key = `${t.node_ip}/${t.name}`
      if (!stillOpen.has(key) && !dismissed.has(key)) {
        dismissed.add(key)
        changed = true
      }
    }
  }
  return changed ? Array.from(dismissed) : currentDismissed
}

function cleanupClosedEphemeralTabs(
  removed: PaneTab[],
  workspaces: Record<string, Workspace>,
  overrideActiveId?: string,
  overrideActiveTabs?: Record<string, PaneTab>,
  floatingPanes: FloatingPaneItem[] = state.floatingPanes,
): void {
  const now = Date.now()
  pruneExpiredUndoProtected(now)
  const stillOpen = collectAllOpenSessionKeys(
    workspaces,
    overrideActiveId,
    overrideActiveTabs,
    floatingPanes,
  )
  const killed = new Set<string>()
  for (const t of removed) {
    if (t.kind !== 'terminal' || !t.ephemeral) continue
    const key = `${t.node_ip}/${t.name}`
    if (stillOpen.has(key) || killed.has(key)) continue
    const undoExp = undoProtectedSessions.get(key)
    if (undoExp && undoExp > now) {
      // Soft-closed with active Undo-Close grace window: keep PTY alive in PtyDaemon hold buffer
      continue
    }
    undoProtectedSessions.delete(key)
    killed.add(key)
    protectedSessions.delete(key)
    void kBlockKill(t.node_ip, t.name).catch(() => {
      /* already exited or node unreachable */
    })
  }
}

function splitSpecToDirPlace(split: 'right' | 'down' | 'left' | 'up'): {
  dir: SplitDir
  place: SplitPlace
} {
  switch (split) {
    case 'right':
      return { dir: 'row', place: 'after' }
    case 'left':
      return { dir: 'row', place: 'before' }
    case 'down':
      return { dir: 'col', place: 'after' }
    case 'up':
      return { dir: 'col', place: 'before' }
  }
}

function dropZoneToDirPlace(zone: Exclude<DropZone, 'center'>): {
  dir: SplitDir
  place: SplitPlace
} {
  switch (zone) {
    case 'right':
      return { dir: 'row', place: 'after' }
    case 'left':
      return { dir: 'row', place: 'before' }
    case 'bottom':
      return { dir: 'col', place: 'after' }
    case 'top':
      return { dir: 'col', place: 'before' }
  }
}

function createTab(spec: NewPaneTab): PaneTab {
  const id = uid('t')
  return { ...spec, id } as PaneTab
}

/**
 * If a session was previously living in its own standalone 1-pane workspace and is now
 * split/added into ANOTHER workspace, absorb that standalone workspace so the sidebar
 * automatically groups both panes into one clean Workspace item!
 */
function absorbStandaloneWorkspaceForSession(
  workspaces: Record<string, Workspace>,
  workspaceOrder: string[],
  activeWorkspaceId: string,
  nodeIp: string,
  name: string,
): { workspaces: Record<string, Workspace>; workspaceOrder: string[] } {
  let changed = false
  const nextWs = { ...workspaces }
  const nextOrder = workspaceOrder.filter((wid) => {
    if (wid === activeWorkspaceId) return true
    const ws = nextWs[wid]
    if (!ws) return false
    const tabList = Object.values(ws.layout.tabs)
    if (
      tabList.length === 1 &&
      tabList[0].kind === 'terminal' &&
      tabList[0].node_ip === nodeIp &&
      tabList[0].name === name
    ) {
      delete nextWs[wid]
      changed = true
      return false
    }
    return true
  })
  return changed ? { workspaces: nextWs, workspaceOrder: nextOrder } : { workspaces, workspaceOrder }
}

export function workspaceOrderedTabs(ws: Workspace): PaneTab[] {
  const out: PaneTab[] = []
  for (const gid of listGroupIds(ws.layout.root)) {
    const g = ws.layout.groups[gid]
    if (!g) continue
    const tid = g.activeTabId || g.tabIds[0]
    if (tid && ws.layout.tabs[tid]) out.push(ws.layout.tabs[tid])
  }
  return out
}

export function tabTitle(tab: PaneTab, labels?: Labels, prefix: string = 'kore-'): string {
  switch (tab.kind) {
    case 'terminal': {
      const key = `${tab.node_ip}/${tab.name}`
      return labels?.sessions?.[key]?.name || tab.label || stripPrefix(tab.name, prefix)
    }
    case 'browser':
      return tab.title || hostOf(tab.url) || '浏览器'
    case 'files':
      if (tab.selectedFile) return baseName(tab.selectedFile)
      return tab.path ? baseName(tab.path) : tab.root ? baseName(tab.root) : '文件'
    case 'overview':
      return '总览'
  }
}

export function tabSubtitle(tab: PaneTab): string {
  switch (tab.kind) {
    case 'terminal':
      return tab.node || ''
    case 'files':
      return tab.nodeName || ''
    case 'browser':
      return tab.title ? hostOf(tab.url) : ''
    case 'overview':
      return ''
  }
}

export function workspaceTitle(ws: Workspace, labels?: Labels, prefix: string = 'kore-'): string {
  if (ws.title) return ws.title
  const panes = workspaceOrderedTabs(ws)
  const primary =
    panes.find((t) => t.kind === 'terminal' && !t.ephemeral) ||
    panes[0]
  if (!primary) return '空白工作区'
  return tabTitle(primary, labels, prefix)
}

export const paneStore = {
  get(): PaneState {
    return state
  },

  subscribe,

  activeGroupId(): string {
    return resolveGroupId(state)
  },

  activeWorkspace(): Workspace | null {
    return state.workspaces[state.activeWorkspaceId] ?? null
  },

  activeTab(): PaneTab | null {
    const gid = resolveGroupId(state)
    const g = state.groups[gid]
    if (!g || !g.activeTabId) return null
    return state.tabs[g.activeTabId] ?? null
  },

  contextSessionTab(excludeGroupId?: string): TerminalPaneTab | null {
    const orderedIds = listGroupIds(state.root)
    const candidates: string[] = []
    const push = (gid: string | undefined) => {
      if (gid && gid !== excludeGroupId && state.groups[gid] && !candidates.includes(gid)) {
        candidates.push(gid)
      }
    }
    push(state.focusedGroupId)
    if (excludeGroupId) {
      const idx = orderedIds.indexOf(excludeGroupId)
      if (idx > 0) push(orderedIds[idx - 1])
    }
    for (const gid of orderedIds) push(gid)

    for (const gid of candidates) {
      const g = state.groups[gid]
      const active = g?.activeTabId ? state.tabs[g.activeTabId] : null
      if (active && active.kind === 'terminal') {
        return active
      }
    }
    return null
  },

  // ---- Workspace lifecycle & atomic switching ----

  activateWorkspace(workspaceId: string): void {
    const ws = state.workspaces[workspaceId]
    if (!ws) return
    if (state.activeWorkspaceId === workspaceId && state.mainMode === 'workbench') return
    // Flush current workspace layout before switching
    const curWs = state.workspaces[state.activeWorkspaceId]
    const nextWorkspaces = curWs
      ? {
          ...state.workspaces,
          [curWs.id]: {
            ...curWs,
            layout: {
              root: state.root,
              groups: state.groups,
              tabs: state.tabs,
              focusedGroupId: state.focusedGroupId,
              zoomedGroupId: state.zoomedGroupId,
            },
          },
        }
      : state.workspaces
    commit(
      projectWorkspace(
        {
          ...state,
          workspaces: nextWorkspaces,
          mainMode: 'workbench',
        },
        workspaceId,
      ),
      { skipSyncActive: true },
    )
  },

  createWorkspace(opts?: {
    title?: string
    node_ip?: string
    cwd?: string
    pinned?: boolean
  }): string {
    const ws = createEmptyWorkspace(opts?.node_ip || '', opts?.cwd || '~', opts?.title?.trim() || undefined)
    if (opts?.pinned) ws.pinned = true
    const curWs = state.workspaces[state.activeWorkspaceId]
    const nextWorkspaces: Record<string, Workspace> = {
      ...state.workspaces,
      ...(curWs
        ? {
            [curWs.id]: {
              ...curWs,
              layout: {
                root: state.root,
                groups: state.groups,
                tabs: state.tabs,
                focusedGroupId: state.focusedGroupId,
                zoomedGroupId: state.zoomedGroupId,
              },
            },
          }
        : {}),
      [ws.id]: ws,
    }
    commit(
      projectWorkspace(
        {
          ...state,
          workspaces: nextWorkspaces,
          workspaceOrder: [...state.workspaceOrder, ws.id],
          mainMode: 'workbench',
        },
        ws.id,
      ),
      { skipSyncActive: true },
    )
    return ws.id
  },

  createWorkspaceWithTab(
    tabSpec: NewPaneTab,
    meta: { node_ip: string; cwd?: string; title?: string; pinned?: boolean },
  ): string {
    const tab = createTab(tabSpec)
    const groupId = uid('g')
    const layout: WorkspaceLayout = {
      root: { type: 'group', groupId },
      groups: { [groupId]: { id: groupId, tabIds: [tab.id], activeTabId: tab.id } },
      tabs: { [tab.id]: tab },
      focusedGroupId: groupId,
      zoomedGroupId: null,
    }
    const now = Date.now()
    const ws: Workspace = {
      id: uid('ws'),
      title: meta.title,
      node_ip: meta.node_ip,
      cwd: normalizeProjectPath(meta.cwd || '~'),
      pinned: meta.pinned,
      layout,
      createdAt: now,
      updatedAt: now,
    }
    const curWs = state.workspaces[state.activeWorkspaceId]
    const nextWorkspaces: Record<string, Workspace> = {
      ...state.workspaces,
      ...(curWs
        ? {
            [curWs.id]: {
              ...curWs,
              layout: {
                root: state.root,
                groups: state.groups,
                tabs: state.tabs,
                focusedGroupId: state.focusedGroupId,
                zoomedGroupId: state.zoomedGroupId,
              },
            },
          }
        : {}),
      [ws.id]: ws,
    }
    // Remove placeholder empty initial workspace if it had zero tabs and no title
    let nextOrder = [...state.workspaceOrder, ws.id]
    if (
      curWs &&
      Object.keys(state.tabs).length === 0 &&
      !curWs.title &&
      !curWs.pinned &&
      state.workspaceOrder.length === 1
    ) {
      delete nextWorkspaces[curWs.id]
      nextOrder = [ws.id]
    }
    const nextDismissed =
      tabSpec.kind === 'terminal'
        ? state.dismissedSessions.filter((k) => k !== `${tabSpec.node_ip}/${tabSpec.name}`)
        : state.dismissedSessions
    commit(
      projectWorkspace(
        {
          ...state,
          workspaces: nextWorkspaces,
          workspaceOrder: nextOrder,
          dismissedSessions: nextDismissed,
          mainMode: 'workbench',
        },
        ws.id,
      ),
      { skipSyncActive: true },
    )
    return ws.id
  },

  togglePinWorkspace(workspaceId: string): void {
    const ws = state.workspaces[workspaceId]
    if (!ws) return
    commit(
      {
        ...state,
        workspaces: {
          ...state.workspaces,
          [workspaceId]: { ...ws, pinned: !ws.pinned },
        },
      },
      { skipSyncActive: true },
    )
  },

  renameWorkspace(workspaceId: string, title: string): void {
    const ws = state.workspaces[workspaceId]
    if (!ws) return
    const clean = title.trim() || undefined
    commit(
      {
        ...state,
        workspaces: {
          ...state.workspaces,
          [workspaceId]: { ...ws, title: clean },
        },
      },
      { skipSyncActive: true },
    )
    v21Driver?.syncRenameWorkspace(ws.v21SessionId, ws.v21WindowId, clean)
  },

  closeWorkspace(workspaceId: string): void {
    const ws = state.workspaces[workspaceId]
    if (!ws) return
    const removedTabs = Object.values(
      workspaceId === state.activeWorkspaceId ? state.tabs : ws.layout.tabs,
    )

    const nextWorkspaces = { ...state.workspaces }
    delete nextWorkspaces[workspaceId]
    const nextOrder = state.workspaceOrder.filter((id) => id !== workspaceId && nextWorkspaces[id])
    const nextDismissed = computeNextDismissedSessions(
      removedTabs,
      state.dismissedSessions,
      nextWorkspaces,
      state.floatingPanes,
    )

    if (nextOrder.length === 0) {
      const fresh = createEmptyWorkspace()
      const finalWs = { [fresh.id]: fresh }
      commit(
        projectWorkspace(
          {
            ...state,
            workspaces: finalWs,
            workspaceOrder: [fresh.id],
            dismissedSessions: nextDismissed,
            mainMode: 'overview',
          },
          fresh.id,
        ),
        { skipSyncActive: true },
      )
      cleanupClosedEphemeralTabs(removedTabs, finalWs)
      v21Driver?.syncCloseWorkspace(ws, removedTabs)
      return
    }

    const nextActiveId =
      state.activeWorkspaceId === workspaceId ? nextOrder[0] : state.activeWorkspaceId
    commit(
      projectWorkspace(
        {
          ...state,
          workspaces: nextWorkspaces,
          workspaceOrder: nextOrder,
          dismissedSessions: nextDismissed,
        },
        nextActiveId,
      ),
      { skipSyncActive: true },
    )
    cleanupClosedEphemeralTabs(removedTabs, nextWorkspaces)
    v21Driver?.syncCloseWorkspace(ws, removedTabs)
  },

  // ---- Pane operations inside the active workspace ----

  focusGroup(groupId: string): void {
    if (!state.groups[groupId] || !hasGroup(state.root, groupId)) return
    const prevZoomedTab = state.zoomedGroupId
      ? groupActiveTab(state.groups, state.tabs, state.zoomedGroupId)
      : null
    const nextZoom =
      state.zoomedGroupId && state.zoomedGroupId !== groupId ? null : state.zoomedGroupId
    if (state.focusedGroupId === groupId && state.zoomedGroupId === nextZoom) return
    const ws = state.workspaces[state.activeWorkspaceId]
    commit({ ...state, focusedGroupId: groupId, zoomedGroupId: nextZoom })
    if (prevZoomedTab && nextZoom === null) {
      v21Driver?.syncZoom(ws?.v21SessionId, ws?.v21WindowId, null, prevZoomedTab)
    }
  },

  activateTab(groupId: string, tabId: string): void {
    const g = state.groups[groupId]
    if (!g || !g.tabIds.includes(tabId) || !state.tabs[tabId]) return
    if (g.activeTabId === tabId && state.focusedGroupId === groupId && state.mainMode === 'workbench') return
    commit({
      ...state,
      groups: {
        ...state.groups,
        [groupId]: { ...g, activeTabId: tabId },
      },
      focusedGroupId: groupId,
      zoomedGroupId: state.zoomedGroupId && state.zoomedGroupId !== groupId ? null : state.zoomedGroupId,
      mainMode: 'workbench',
    })
  },

  openTab(
    tabSpec: NewPaneTab,
    opts?: {
      groupId?: string
      split?: 'right' | 'down' | 'left' | 'up'
      dedupe?: boolean
      focus?: boolean
    },
  ): string {
    const targetGroupId = resolveGroupId(state, opts?.groupId)
    const dedupe = opts?.dedupe ?? true
    const shouldFocus = opts?.focus !== false
    const nextDismissedForSpec =
      tabSpec.kind === 'terminal'
        ? state.dismissedSessions.filter((k) => k !== `${tabSpec.node_ip}/${tabSpec.name}`)
        : state.dismissedSessions

    if (!opts?.split && dedupe) {
      const hit = findHitInLayout(state, tabSpec)
      if (hit) {
        const g = state.groups[hit.groupId]
        const prevTab = state.tabs[hit.tabId]
        let nextTabs = state.tabs
        if (prevTab && prevTab.kind === 'terminal' && tabSpec.kind === 'terminal') {
          const merged: PaneTab = {
            id: prevTab.id,
            kind: 'terminal',
            blockId: tabSpec.blockId ?? prevTab.blockId,
            node_ip: prevTab.node_ip,
            name: prevTab.name,
            writable: tabSpec.writable,
            label: tabSpec.label ?? prevTab.label,
            node: tabSpec.node ?? prevTab.node,
            provider: tabSpec.provider ?? prevTab.provider,
            runtime: tabSpec.runtime ?? prevTab.runtime,
            cwd: tabSpec.cwd ?? prevTab.cwd,
            window: prevTab.window,
            pane: prevTab.pane,
            ephemeral: tabSpec.ephemeral ?? prevTab.ephemeral,
          }
          nextTabs = { ...state.tabs, [hit.tabId]: merged }
        }
        commit({
          ...state,
          tabs: nextTabs,
          groups: {
            ...state.groups,
            [hit.groupId]: { ...g, tabIds: [hit.tabId], activeTabId: hit.tabId },
          },
          dismissedSessions: nextDismissedForSpec,
          focusedGroupId: shouldFocus ? hit.groupId : state.focusedGroupId,
          zoomedGroupId: shouldFocus
            ? state.zoomedGroupId && state.zoomedGroupId !== hit.groupId
              ? null
              : state.zoomedGroupId
            : state.zoomedGroupId,
          mainMode: shouldFocus ? 'workbench' : state.mainMode,
        })
        return hit.tabId
      }
    }

    const tab = createTab(tabSpec)
    let nextWorkspaces = state.workspaces
    let nextOrder = state.workspaceOrder
    if (tabSpec.kind === 'terminal') {
      const absorbed = absorbStandaloneWorkspaceForSession(
        nextWorkspaces,
        nextOrder,
        state.activeWorkspaceId,
        tabSpec.node_ip,
        tabSpec.name,
      )
      nextWorkspaces = absorbed.workspaces
      nextOrder = absorbed.workspaceOrder
    }

    if (opts?.split) {
      const { dir, place } = splitSpecToDirPlace(opts.split)
      const anchorTab = groupActiveTab(state.groups, state.tabs, targetGroupId)
      const v21Sid = activeV21SessionId()
      const newGroupId = uid('g')
      const inserted = insertGroupSplit(state.root, targetGroupId, dir, place, newGroupId, uid('s'))
      if (inserted) {
        const nextRoot = state.autoBalance ? balanceSplitTree(inserted, { force: false }) : inserted
        const newGroup: TabGroup = { id: newGroupId, tabIds: [tab.id], activeTabId: tab.id }
        commit({
          ...state,
          workspaces: nextWorkspaces,
          workspaceOrder: nextOrder,
          dismissedSessions: nextDismissedForSpec,
          root: nextRoot,
          groups: { ...state.groups, [newGroupId]: newGroup },
          tabs: { ...state.tabs, [tab.id]: tab },
          focusedGroupId: shouldFocus ? newGroupId : state.focusedGroupId,
          zoomedGroupId: shouldFocus ? null : state.zoomedGroupId,
          mainMode: shouldFocus ? 'workbench' : state.mainMode,
        })
        v21Driver?.syncCreateSplitTab(v21Sid, anchorTab, tab, dir, place, { focus: shouldFocus })
        return tab.id
      }
    }

    // Single-slot pane replacement (no multi-tab clutter!)
    const targetGroup = state.groups[targetGroupId]
    const v21Sid = activeV21SessionId()
    const wasEmptySlot = targetGroup.tabIds.length === 0
    const emptySlotSibling = wasEmptySlot
      ? findSiblingSplitForGroup(state.root, targetGroupId, state.groups, state.tabs)
      : null
    const replacedTabs: PaneTab[] = []
    const nextTabs = { ...state.tabs }
    for (const oldId of targetGroup.tabIds) {
      if (nextTabs[oldId]) {
        replacedTabs.push(nextTabs[oldId])
        delete nextTabs[oldId]
      }
    }
    nextTabs[tab.id] = tab
    const nextGroup: TabGroup = {
      ...targetGroup,
      tabIds: [tab.id],
      activeTabId: tab.id,
    }
    commit({
      ...state,
      workspaces: nextWorkspaces,
      workspaceOrder: nextOrder,
      dismissedSessions: nextDismissedForSpec,
      groups: { ...state.groups, [targetGroupId]: nextGroup },
      tabs: nextTabs,
      focusedGroupId: shouldFocus ? targetGroupId : state.focusedGroupId,
      zoomedGroupId: shouldFocus
        ? state.zoomedGroupId && state.zoomedGroupId !== targetGroupId
          ? null
          : state.zoomedGroupId
        : state.zoomedGroupId,
      mainMode: shouldFocus ? 'workbench' : state.mainMode,
    })
    if (emptySlotSibling) {
      v21Driver?.syncCreateSplitTab(
        v21Sid,
        emptySlotSibling.anchorTab,
        tab,
        emptySlotSibling.dir,
        emptySlotSibling.place,
        { ratio: emptySlotSibling.ratio, focus: shouldFocus },
      )
    }
    if (replacedTabs.length > 0) {
      cleanupClosedEphemeralTabs(replacedTabs, state.workspaces, state.activeWorkspaceId, nextTabs)
      v21Driver?.syncCloseTabs(v21Sid, replacedTabs)
    }
    return tab.id
  },

  openSession(
    session: {
      node_ip: string
      name: string
      writable: boolean
      blockId?: string
      label?: string
      node?: string
      provider?: string
      runtime?: string
      cwd?: string
    },
    opts?: { groupId?: string; split?: 'right' | 'down' },
  ): string {
    const spec: NewPaneTab = {
      kind: 'terminal',
      ...(session.blockId ? { blockId: session.blockId } : {}),
      node_ip: session.node_ip,
      name: session.name,
      writable: session.writable,
      label: session.label,
      node: session.node,
      provider: session.provider,
      runtime: session.runtime || 'native-pty',
      cwd: session.cwd,
    }

    // If explicitly targeting a split or a specific pane inside the CURRENT workspace
    if (opts?.split || opts?.groupId) {
      return this.openTab(spec, { groupId: opts.groupId, split: opts.split, dedupe: !opts.split })
    }

    // Workspace-level open (from Overview, CommandPalette, or NewSession):
    // 0) If this session is currently floating or already in ANY workspace -> focus it (matching by
    //    `(node_ip, name)` or `blockId` fallback) and backfill `blockId` / live session metadata.
    const matched = findTerminalSessionMatch(state, session)
    if (matched?.kind === 'floating') {
      const prevTab = matched.tab
      const needsUpdate =
        (session.blockId && prevTab.blockId !== session.blockId) ||
        (session.provider && prevTab.provider !== session.provider) ||
        (session.name && prevTab.name !== session.name) ||
        (session.node_ip && prevTab.node_ip !== session.node_ip)
      if (needsUpdate) {
        const updatedTab: TerminalPaneTab = {
          ...prevTab,
          ...(session.blockId ? { blockId: session.blockId } : {}),
          ...(session.provider ? { provider: session.provider } : {}),
          node_ip: session.node_ip || prevTab.node_ip,
          name: session.name || prevTab.name,
        }
        const nextFloats = state.floatingPanes.map((p) =>
          p.id === matched.floatingId ? { ...p, tab: updatedTab } : p,
        )
        commit({ ...state, floatingPanes: nextFloats }, { skipSyncActive: true })
      }
      this.bringFloatingToFront(matched.floatingId)
      return matched.tabId
    }

    // 1) If this session already belongs to ANY workspace -> switch atomically to that workspace!
    if (matched?.kind === 'workspace') {
      this.activateWorkspace(matched.workspaceId)
      const patch: Partial<TerminalPaneTab> = {}
      if (session.provider && matched.tab.provider !== session.provider) {
        patch.provider = session.provider
      }
      if (session.blockId && matched.tab.blockId !== session.blockId) {
        patch.blockId = session.blockId
      }
      if (session.name && matched.tab.name !== session.name) {
        patch.name = session.name
      }
      if (session.node_ip && matched.tab.node_ip !== session.node_ip) {
        patch.node_ip = session.node_ip
      }
      if (Object.keys(patch).length > 0) {
        this.updateTab(matched.tabId, patch)
      }
      this.focusGroup(matched.groupId)
      return matched.tabId
    }

    // 2) Otherwise -> create a fresh Workspace for this session and switch to it!
    const wsId = this.createWorkspaceWithTab(spec, {
      node_ip: session.node_ip,
      cwd: session.cwd || '~',
    })
    const activeTab = state.workspaces[wsId]?.layout.tabs
    return activeTab ? Object.keys(activeTab)[0] || '' : ''
  },

  openBrowser(
    url: string,
    opts?: {
      groupId?: string
      split?: 'right' | 'down' | 'left' | 'up'
      focus?: boolean
      title?: string
      blockId?: string
    },
  ): string {
    const normalized = url.trim() ? normUrl(url.trim()) : ''
    return this.openTab(
      {
        kind: 'browser',
        url: normalized,
        ...(opts?.title ? { title: opts.title } : {}),
        ...(opts?.blockId ? { blockId: opts.blockId } : {}),
      },
      { groupId: opts?.groupId, split: opts?.split, focus: opts?.focus },
    )
  },

  openFiles(
    spec: {
      node_ip: string
      root: string
      path: string
      nodeName?: string
      selectedFile?: string
      blockId?: string
    },
    opts?: { groupId?: string; split?: 'right' | 'down' | 'left' | 'up'; focus?: boolean },
  ): string {
    return this.openTab(
      {
        kind: 'files',
        ...(spec.blockId ? { blockId: spec.blockId } : {}),
        node_ip: spec.node_ip,
        root: spec.root,
        path: spec.path || spec.root,
        nodeName: spec.nodeName,
        selectedFile: spec.selectedFile,
      },
      opts,
    )
  },

  updateTab(tabId: string, patch: Partial<PaneTab>): void {
    const prev = state.tabs[tabId]
    if (!prev) return
    const next = { ...prev, ...patch, id: prev.id } as PaneTab
    const v21Sid = activeV21SessionId()
    commit({
      ...state,
      tabs: { ...state.tabs, [tabId]: next },
    })
    if (
      (next.kind === 'browser' &&
        (prev.kind !== 'browser' || next.url !== prev.url || next.title !== prev.title)) ||
      (next.kind === 'files' &&
        (prev.kind !== 'files' ||
          next.path !== prev.path ||
          next.selectedFile !== prev.selectedFile))
    ) {
      v21Driver?.syncTabConfig(v21Sid, next)
    }
  },

  closeTab(groupId: string, tabId: string): void {
    const g = state.groups[groupId]
    if (!g || !g.tabIds.includes(tabId)) return
    this.closeGroup(groupId)
  },

  closeOtherTabs(_groupId: string, _keepTabId: string): void {
    // Single-slot panes never hold extra tabs
  },

  reorderTab(_groupId: string, _tabId: string, _toIndex: number): void {
    // Single-slot panes do not reorder tabs within a pane
  },

  moveTab(
    tabId: string,
    fromGroupId: string,
    targetGroupId: string,
    zone: DropZone,
    _insertIndex?: number,
  ): void {
    const fromGroup = state.groups[fromGroupId]
    const targetGroup = state.groups[targetGroupId]
    if (!fromGroup || !targetGroup || !fromGroup.tabIds.includes(tabId) || !state.tabs[tabId]) return
    if (fromGroupId === targetGroupId) return

    if (zone === 'center') {
      // Swap the single panes between fromGroup and targetGroup
      const movingTab = state.tabs[tabId]
      const targetTabId = targetGroup.activeTabId
      const targetTab = targetTabId ? state.tabs[targetTabId] : null
      const v21Sid = activeV21SessionId()
      const nextGroups: Record<string, TabGroup> = {
        ...state.groups,
        [targetGroupId]: { ...targetGroup, tabIds: [tabId], activeTabId: tabId },
        [fromGroupId]: targetTabId
          ? { ...fromGroup, tabIds: [targetTabId], activeTabId: targetTabId }
          : { ...fromGroup, tabIds: [], activeTabId: null },
      }
      commit({
        ...state,
        groups: nextGroups,
        focusedGroupId: targetGroupId,
        zoomedGroupId:
          state.zoomedGroupId && state.zoomedGroupId !== targetGroupId ? null : state.zoomedGroupId,
      })
      if (movingTab && targetTab) {
        v21Driver?.syncSwapBlocks(v21Sid, movingTab, targetTab)
      }
      return
    }

    // Edge drop: split targetGroupId in direction of `zone` and collapse emptied fromGroup
    const movingTab = state.tabs[tabId]
    const targetTab = groupActiveTab(state.groups, state.tabs, targetGroupId)
    const v21Sid = activeV21SessionId()
    const newGroupId = uid('g')
    const { dir, place } = dropZoneToDirPlace(zone)
    let nextRoot = insertGroupSplit(state.root, targetGroupId, dir, place, newGroupId, uid('s'))
    if (!nextRoot) return

    const nextGroups: Record<string, TabGroup> = {
      ...state.groups,
      [newGroupId]: { id: newGroupId, tabIds: [tabId], activeTabId: tabId },
    }
    const collapsed = removeGroupFromTree(nextRoot, fromGroupId)
    if (collapsed) {
      nextRoot = collapsed
      delete nextGroups[fromGroupId]
    } else {
      nextGroups[fromGroupId] = { ...fromGroup, tabIds: [], activeTabId: null }
    }

    commit({
      ...state,
      root: state.autoBalance ? balanceSplitTree(nextRoot, { force: false }) : nextRoot,
      groups: nextGroups,
      focusedGroupId: newGroupId,
      zoomedGroupId: null,
    })
    v21Driver?.syncMoveBlock(v21Sid, movingTab, targetTab, dir, place)
  },

  splitGroup(
    groupId: string,
    dir: SplitDir,
    initialTab?: NewPaneTab,
    opts?: {
      place?: SplitPlace
      ratio?: number
      focus?: boolean
      split?: 'right' | 'down' | 'left' | 'up'
    },
  ): string {
    const targetGroupId = resolveGroupId(state, groupId)
    const anchorTab = groupActiveTab(state.groups, state.tabs, targetGroupId)
    const v21Sid = activeV21SessionId()
    const newGroupId = uid('g')
    const resolved = opts?.split ? splitSpecToDirPlace(opts.split) : null
    const effectiveDir: SplitDir = resolved ? resolved.dir : dir
    const place: SplitPlace = resolved
      ? resolved.place
      : opts?.place === 'before'
        ? 'before'
        : 'after'
    const shouldFocus = opts?.focus !== false
    const hasCustomRatio = typeof opts?.ratio === 'number' && Number.isFinite(opts.ratio)
    const inserted = insertGroupSplitWithRatio(
      state.root,
      targetGroupId,
      effectiveDir,
      place,
      newGroupId,
      uid('s'),
      hasCustomRatio ? opts!.ratio : 0.5,
      hasCustomRatio,
    )
    if (!inserted) return targetGroupId
    const nextRoot =
      !hasCustomRatio && state.autoBalance ? balanceSplitTree(inserted, { force: false }) : inserted

    const nextTabs = { ...state.tabs }
    let tabIds: string[] = []
    let activeTabId: string | null = null
    let createdTab: PaneTab | null = null
    if (initialTab) {
      const tab = createTab(initialTab)
      createdTab = tab
      nextTabs[tab.id] = tab
      tabIds = [tab.id]
      activeTabId = tab.id
    }

    commit({
      ...state,
      root: nextRoot,
      groups: {
        ...state.groups,
        [newGroupId]: { id: newGroupId, tabIds, activeTabId },
      },
      tabs: nextTabs,
      focusedGroupId: shouldFocus ? newGroupId : state.focusedGroupId,
      zoomedGroupId: shouldFocus ? null : state.zoomedGroupId,
      mainMode: shouldFocus ? 'workbench' : state.mainMode,
    })
    if (createdTab) {
      v21Driver?.syncCreateSplitTab(v21Sid, anchorTab, createdTab, effectiveDir, place, {
        ratio: hasCustomRatio ? opts!.ratio : undefined,
        focus: shouldFocus,
      })
    }
    return newGroupId
  },

  /**
   * Swap two leaf group positions in the active workspace's binary split tree.
   * Preserves each group's ID, tabs, and live terminal instances (zero unmount/restart).
   */
  swapGroups(groupIdA: string, groupIdB: string): boolean {
    if (
      typeof groupIdA !== 'string' ||
      typeof groupIdB !== 'string' ||
      !groupIdA ||
      !groupIdB ||
      groupIdA === groupIdB
    ) {
      return false
    }
    if (!state.groups[groupIdA] || !state.groups[groupIdB]) return false
    if (!hasGroup(state.root, groupIdA) || !hasGroup(state.root, groupIdB)) return false
    const tabA = groupActiveTab(state.groups, state.tabs, groupIdA)
    const tabB = groupActiveTab(state.groups, state.tabs, groupIdB)
    const v21Sid = activeV21SessionId()
    const nextRoot = swapGroupsInTree(state.root, groupIdA, groupIdB)
    if (nextRoot === state.root) return false
    commit({
      ...state,
      root: nextRoot,
      zoomedGroupId: null,
      mainMode: 'workbench',
    })
    v21Driver?.syncSwapBlocks(v21Sid, tabA, tabB)
    return true
  },

  /**
   * Remove `sourceGroupId` from its current split branch (pruning its empty parent)
   * and re-insert the SAME group beside `anchorGroupId` in `direction` with `ratio` (default 0.5).
   * Keeps `sourceGroupId` and its tabs intact so live terminals are never unmounted.
   */
  moveGroupRelative(
    sourceGroupId: string,
    direction: 'left' | 'right' | 'above' | 'below',
    anchorGroupId: string,
    ratio?: number,
  ): boolean {
    if (
      typeof sourceGroupId !== 'string' ||
      typeof anchorGroupId !== 'string' ||
      !sourceGroupId ||
      !anchorGroupId ||
      sourceGroupId === anchorGroupId
    ) {
      return false
    }
    if (!state.groups[sourceGroupId] || !state.groups[anchorGroupId]) return false
    if (!hasGroup(state.root, sourceGroupId) || !hasGroup(state.root, anchorGroupId)) return false

    const movingTab = groupActiveTab(state.groups, state.tabs, sourceGroupId)
    const anchorTab = groupActiveTab(state.groups, state.tabs, anchorGroupId)
    const v21Sid = activeV21SessionId()

    const pruned = removeGroupFromTree(state.root, sourceGroupId)
    if (!pruned || !hasGroup(pruned, anchorGroupId)) return false

    const dir: SplitDir = direction === 'left' || direction === 'right' ? 'row' : 'col'
    const place: SplitPlace = direction === 'left' || direction === 'above' ? 'before' : 'after'
    const hasCustomRatio = typeof ratio === 'number' && Number.isFinite(ratio)
    const inserted = insertGroupSplitWithRatio(
      pruned,
      anchorGroupId,
      dir,
      place,
      sourceGroupId,
      uid('s'),
      hasCustomRatio ? ratio : 0.5,
      hasCustomRatio,
    )
    if (!inserted) return false

    const nextRoot =
      !hasCustomRatio && state.autoBalance ? balanceSplitTree(inserted, { force: false }) : inserted

    commit({
      ...state,
      root: nextRoot,
      focusedGroupId: sourceGroupId,
      zoomedGroupId: null,
      mainMode: 'workbench',
    })
    v21Driver?.syncMoveBlock(v21Sid, movingTab, anchorTab, dir, place, hasCustomRatio ? ratio : undefined)
    return true
  },

  closeGroup(groupId: string): void {
    const g = state.groups[groupId]
    if (!g) return
    const v21Sid = activeV21SessionId()
    const removed: PaneTab[] = []
    const nextTabs = { ...state.tabs }
    for (const tid of g.tabIds) {
      if (nextTabs[tid]) removed.push(nextTabs[tid])
      delete nextTabs[tid]
    }
    const nextDismissed = computeNextDismissedSessions(
      removed,
      state.dismissedSessions,
      state.workspaces,
      state.floatingPanes,
      state.activeWorkspaceId,
      nextTabs,
    )

    const ids = listGroupIds(state.root)
    if (ids.length <= 1) {
      // Closing the last pane in a workspace closes the workspace cleanly!
      if (state.workspaceOrder.length > 1) {
        this.closeWorkspace(state.activeWorkspaceId)
        return
      }
      commit({
        ...state,
        groups: {
          ...state.groups,
          [groupId]: { id: groupId, tabIds: [], activeTabId: null },
        },
        tabs: nextTabs,
        dismissedSessions: nextDismissed,
        zoomedGroupId: null,
      })
      cleanupClosedEphemeralTabs(removed, state.workspaces, state.activeWorkspaceId, nextTabs)
      v21Driver?.syncCloseTabs(v21Sid, removed)
      return
    }

    const collapsed = removeGroupFromTree(state.root, groupId)
    if (!collapsed) return
    const nextRoot = state.autoBalance ? balanceSplitTree(collapsed, { force: false }) : collapsed
    const nextGroups = { ...state.groups }
    delete nextGroups[groupId]
    const remaining = listGroupIds(nextRoot)
    const nextFocused = state.focusedGroupId === groupId ? remaining[0] : state.focusedGroupId

    commit({
      ...state,
      root: nextRoot,
      groups: nextGroups,
      tabs: nextTabs,
      dismissedSessions: nextDismissed,
      focusedGroupId: nextFocused,
      zoomedGroupId: normalizeZoom(nextRoot, state.zoomedGroupId === groupId ? null : state.zoomedGroupId),
    })
    cleanupClosedEphemeralTabs(removed, state.workspaces, state.activeWorkspaceId, nextTabs)
    v21Driver?.syncCloseTabs(v21Sid, removed)
  },

  setSplitRatio(
    splitId: string,
    ratio: number,
    opts?: { manual?: boolean; persistNow?: boolean },
  ): void {
    if (!Number.isFinite(ratio)) return
    const clamped = Math.max(0.08, Math.min(0.92, ratio))
    const manual = opts?.manual ?? true
    const nextRoot = updateSplitRatio(state.root, splitId, clamped, manual)
    if (nextRoot === state.root) return
    const v21Sid = activeV21SessionId()
    commit(
      { ...state, root: nextRoot },
      { deferPersist: !opts?.persistNow },
    )
    v21Driver?.syncSplitResize(v21Sid, nextRoot, state.groups, state.tabs, splitId, clamped, {
      immediate: opts?.persistNow,
    })
  },

  flushPersist(): void {
    flushPendingPersist()
  },

  setZoom(groupId: string | null, mode: 'toggle' | 'on' | 'off' = 'toggle'): string | null {
    const ids = listGroupIds(state.root)
    const ws = state.workspaces[state.activeWorkspaceId]
    const prevZoomedTab = state.zoomedGroupId
      ? groupActiveTab(state.groups, state.tabs, state.zoomedGroupId)
      : null
    if (mode === 'off' || (groupId === null && mode !== 'on')) {
      if (state.zoomedGroupId !== null) {
        commit({ ...state, zoomedGroupId: null })
        v21Driver?.syncZoom(ws?.v21SessionId, ws?.v21WindowId, null, prevZoomedTab)
      }
      return null
    }
    if (
      groupId !== null &&
      (typeof groupId !== 'string' || !groupId || !state.groups[groupId] || !ids.includes(groupId))
    ) {
      return null
    }
    const targetId = groupId !== null ? groupId : resolveGroupId(state)

    if (!targetId || !state.groups[targetId] || !ids.includes(targetId)) {
      return null
    }

    if (mode === 'toggle' && state.zoomedGroupId === targetId) {
      commit({ ...state, zoomedGroupId: null })
      v21Driver?.syncZoom(ws?.v21SessionId, ws?.v21WindowId, null, prevZoomedTab)
      return null
    }

    if (ids.length <= 1) {
      if (state.zoomedGroupId !== null) {
        commit({ ...state, zoomedGroupId: null })
        v21Driver?.syncZoom(ws?.v21SessionId, ws?.v21WindowId, null, prevZoomedTab)
      }
      return null
    }

    if (state.zoomedGroupId === targetId && state.focusedGroupId === targetId && state.mainMode === 'workbench') {
      return targetId
    }
    const nextZoomedTab = groupActiveTab(state.groups, state.tabs, targetId)
    commit({
      ...state,
      zoomedGroupId: targetId,
      focusedGroupId: targetId,
      mainMode: 'workbench',
    })
    v21Driver?.syncZoom(ws?.v21SessionId, ws?.v21WindowId, nextZoomedTab, prevZoomedTab)
    return targetId
  },

  toggleZoom(groupId: string): void {
    this.setZoom(groupId, 'toggle')
  },

  zoomedGroupId(): string | null {
    return normalizeZoom(state.root, state.zoomedGroupId)
  },

  protectSession(nodeIp: string, fullName: string, ttlMs = 20_000): void {
    protectedSessions.set(`${nodeIp}/${fullName}`, Date.now() + ttlMs)
  },

  markUndoProtected(nodeIp: string, name: string, graceSecs: number): void {
    if (!nodeIp || !name || graceSecs <= 0) return
    pruneExpiredUndoProtected()
    undoProtectedSessions.set(`${nodeIp}/${name}`, Date.now() + Math.max(1, graceSecs) * 1000)
  },

  clearUndoProtected(nodeIp: string, name: string): void {
    if (!nodeIp || !name) return
    undoProtectedSessions.delete(`${nodeIp}/${name}`)
  },

  isUndoProtected(nodeIp: string, name: string): boolean {
    const key = `${nodeIp}/${name}`
    const exp = undoProtectedSessions.get(key)
    if (!exp) return false
    if (exp <= Date.now()) {
      undoProtectedSessions.delete(key)
      return false
    }
    return true
  },

  scheduleLayoutSync(): void {
    v21Driver?.flush()
  },

  /**
   * Synchronize all workspaces with the latest live cluster roster:
   * 1) Prunes killed sessions across EVERY workspace (respecting protectedSessions).
   * 2) Keeps session metadata (cwd/label/provider/runtime) fresh.
   * 3) Auto-creates a workspace for live persistent sessions not yet in any workspace
   *    and not explicitly dismissed by the user.
   */
  syncRoster(
    sessions: Session[],
    reachableIps: Set<string>,
    labels: Labels,
    prefix: string,
    nodes: Record<string, NodeView>,
  ): void {
    const now = Date.now()
    pruneExpiredUndoProtected(now)
    const byKey = new Map<string, Session>()
    const byBlockId = new Map<string, Session>()
    for (const s of sessions) {
      byKey.set(`${s.node_ip}/${s.name}`, s)
      if (s.entity_id) byBlockId.set(s.entity_id, s)
    }
    lastRosterSessionKeys.clear()
    for (const k of byKey.keys()) lastRosterSessionKeys.add(k)

    for (const [k, exp] of protectedSessions) {
      if (byKey.has(k) || exp <= now) protectedSessions.delete(k)
    }

    let changed = false
    const nextWorkspaces: Record<string, Workspace> = {}
    let nextOrder: string[] = []
    const coveredSessions = new Set<string>()

    // 1. Prune dead tabs & refresh live metadata across every workspace
    for (const wid of state.workspaceOrder) {
      const ws = state.workspaces[wid]
      if (!ws) continue
      const layout: WorkspaceLayout =
        wid === state.activeWorkspaceId
          ? {
              root: state.root,
              groups: state.groups,
              tabs: state.tabs,
              focusedGroupId: state.focusedGroupId,
              zoomedGroupId: state.zoomedGroupId,
            }
          : ws.layout

      const deadTabIds = new Set<string>()
      const nextTabs: Record<string, PaneTab> = { ...layout.tabs }
      let wsNodeIp = ws.node_ip
      let wsCwd = ws.cwd

      for (const tab of Object.values(layout.tabs)) {
        if (tab.kind !== 'terminal') continue
        const key = `${tab.node_ip}/${tab.name}`
        const live = byKey.get(key) ?? (tab.blockId ? byBlockId.get(tab.blockId) : undefined)
        if (!live) {
          if (!protectedSessions.has(key) && reachableIps.has(tab.node_ip)) {
            deadTabIds.add(tab.id)
            delete nextTabs[tab.id]
            changed = true
          } else {
            coveredSessions.add(key)
          }
          continue
        }
        const liveKey = `${live.node_ip}/${live.name}`
        coveredSessions.add(liveKey)
        coveredSessions.add(key)
        const liveCwd = normalizeProjectPath(live.live_cwd || live.cwd || tab.cwd || '~')
        const liveLabel = sessName(live, labels, prefix)
        const liveNode = nodeNameOf(live.node_ip, nodes, labels)
        const liveProvider = effectiveSessionProvider(live)
        const liveBlockId = live.entity_id || tab.blockId
        if (
          tab.name !== live.name ||
          tab.node_ip !== live.node_ip ||
          tab.cwd !== liveCwd ||
          tab.label !== liveLabel ||
          tab.node !== liveNode ||
          tab.provider !== liveProvider ||
          tab.runtime !== live.runtime ||
          tab.blockId !== liveBlockId ||
          Boolean(tab.writable) !== Boolean(live.writable)
        ) {
          nextTabs[tab.id] = {
            ...tab,
            name: live.name,
            node_ip: live.node_ip,
            ...(liveBlockId ? { blockId: liveBlockId } : {}),
            writable: live.writable,
            cwd: liveCwd,
            label: liveLabel,
            node: liveNode,
            provider: liveProvider,
            runtime: live.runtime,
          }
          changed = true
        }
        if (!wsNodeIp) wsNodeIp = live.node_ip
        if (liveCwd !== '~' && (!wsCwd || wsCwd === '~' || wsCwd !== liveCwd)) {
          // Keep workspace anchored to its primary session's live cwd
          const primaryTab = workspaceOrderedTabs(ws)[0]
          if (primaryTab && primaryTab.id === tab.id) {
            wsCwd = liveCwd
          }
        }
      }

      let nextRoot = layout.root
      const nextGroups: Record<string, TabGroup> = {}
      const emptied: string[] = []
      for (const gid of listGroupIds(layout.root)) {
        const g = layout.groups[gid]
        if (!g) continue
        const keptIds = g.tabIds.filter((id) => !deadTabIds.has(id) && nextTabs[id])
        const hadTabs = g.tabIds.length > 0
        nextGroups[gid] = { ...g, tabIds: keptIds, activeTabId: keptIds[0] ?? null }
        if (hadTabs && keptIds.length === 0) emptied.push(gid)
      }

      for (const gid of emptied) {
        if (listGroupIds(nextRoot).length <= 1) break
        const collapsed = removeGroupFromTree(nextRoot, gid)
        if (collapsed) {
          nextRoot = collapsed
          delete nextGroups[gid]
        }
      }

      const remainingTabs = Object.keys(nextTabs).length
      const hadTabsBefore = Object.keys(layout.tabs).length > 0
      if (hadTabsBefore && remainingTabs === 0) {
        // Every session in this workspace died -> drop the dead workspace
        changed = true
        continue
      }

      const validIds = collectGroupIds(nextRoot)
      const nextFocused = validIds.has(layout.focusedGroupId)
        ? layout.focusedGroupId
        : listGroupIds(nextRoot)[0]

      const nextLayout: WorkspaceLayout = {
        root: nextRoot,
        groups: nextGroups,
        tabs: nextTabs,
        focusedGroupId: nextFocused,
        zoomedGroupId: normalizeZoom(nextRoot, layout.zoomedGroupId),
      }
      if (wsNodeIp !== ws.node_ip || wsCwd !== ws.cwd) changed = true
      nextWorkspaces[wid] = { ...ws, node_ip: wsNodeIp, cwd: wsCwd, layout: nextLayout }
      nextOrder.push(wid)
    }

    // Keep floating panes covered (and prune dead floating sessions on reachable nodes)
    const nextFloatingPanes: FloatingPaneItem[] = []
    for (const flt of state.floatingPanes) {
      if (flt.tab.kind === 'terminal') {
        const key = `${flt.tab.node_ip}/${flt.tab.name}`
        const live = byKey.get(key) ?? (flt.tab.blockId ? byBlockId.get(flt.tab.blockId) : undefined)
        if (!live) {
          if (!protectedSessions.has(key) && reachableIps.has(flt.tab.node_ip)) {
            changed = true
            continue
          }
          coveredSessions.add(key)
          nextFloatingPanes.push(flt)
          continue
        }
        const liveKey = `${live.node_ip}/${live.name}`
        coveredSessions.add(liveKey)
        coveredSessions.add(key)
        const liveCwd = normalizeProjectPath(live.live_cwd || live.cwd || flt.tab.cwd || '~')
        const liveLabel = sessName(live, labels, prefix)
        const liveNode = nodeNameOf(live.node_ip, nodes, labels)
        const liveProvider = effectiveSessionProvider(live)
        const liveBlockId = live.entity_id || flt.tab.blockId
        if (
          flt.tab.name !== live.name ||
          flt.tab.node_ip !== live.node_ip ||
          flt.tab.cwd !== liveCwd ||
          flt.tab.label !== liveLabel ||
          flt.tab.node !== liveNode ||
          flt.tab.provider !== liveProvider ||
          flt.tab.runtime !== live.runtime ||
          flt.tab.blockId !== liveBlockId ||
          Boolean(flt.tab.writable) !== Boolean(live.writable)
        ) {
          nextFloatingPanes.push({
            ...flt,
            tab: {
              ...flt.tab,
              name: live.name,
              node_ip: live.node_ip,
              ...(liveBlockId ? { blockId: liveBlockId } : {}),
              writable: live.writable,
              cwd: liveCwd,
              label: liveLabel,
              node: liveNode,
              provider: liveProvider,
              runtime: live.runtime,
            },
          })
          changed = true
        } else {
          nextFloatingPanes.push(flt)
        }
      } else {
        nextFloatingPanes.push(flt)
      }
    }

    // Drop stale dismissed keys for sessions that no longer exist
    const dismissedSet = new Set(state.dismissedSessions.filter((k) => byKey.has(k)))
    if (dismissedSet.size !== state.dismissedSessions.length) changed = true

    // 2. Auto-seed workspaces for live persistent sessions not yet covered & not dismissed
    const persistent = sessions.filter((s) => !s.ephemeral)
    for (const s of persistent) {
      const key = `${s.node_ip}/${s.name}`
      if (coveredSessions.has(key) || dismissedSet.has(key)) continue
      const effProv = effectiveSessionProvider(s)
      const cwd = normalizeProjectPath(s.live_cwd || s.cwd || '~')
      const tab = createTab({
        kind: 'terminal',
        ...(s.entity_id ? { blockId: s.entity_id } : {}),
        node_ip: s.node_ip,
        name: s.name,
        writable: s.writable,
        label: sessName(s, labels, prefix),
        node: nodeNameOf(s.node_ip, nodes, labels),
        provider: effProv,
        runtime: s.runtime || 'native-pty',
        cwd,
      })
      const gid = uid('g')
      const ws: Workspace = {
        id: uid('ws'),
        node_ip: s.node_ip,
        cwd,
        layout: {
          root: { type: 'group', groupId: gid },
          groups: { [gid]: { id: gid, tabIds: [tab.id], activeTabId: tab.id } },
          tabs: { [tab.id]: tab },
          focusedGroupId: gid,
          zoomedGroupId: null,
        },
        createdAt: now,
        updatedAt: now,
      }
      nextWorkspaces[ws.id] = ws
      nextOrder.push(ws.id)
      coveredSessions.add(key)
      changed = true
    }

    // Clean up floating origin workspace map and protect active dock-back origin workspaces from pruning
    const liveFloatingIds = new Set(nextFloatingPanes.map((f) => f.id))
    const floatAnchorWsIds = new Set<string>()
    for (const [fltId, orig] of floatingOriginWorkspaces) {
      if (!liveFloatingIds.has(fltId)) {
        floatingOriginWorkspaces.delete(fltId)
      } else if (orig.workspaceId) {
        floatAnchorWsIds.add(orig.workspaceId)
      }
    }

    // Remove empty placeholder workspace if real workspaces exist now
    if (nextOrder.length > 1) {
      const prunedOrder = nextOrder.filter((wid) => {
        const ws = nextWorkspaces[wid]
        if (
          ws &&
          Object.keys(ws.layout.tabs).length === 0 &&
          !ws.title &&
          !ws.pinned &&
          !floatAnchorWsIds.has(wid)
        ) {
          delete nextWorkspaces[wid]
          changed = true
          return false
        }
        return true
      })
      if (prunedOrder.length > 0) nextOrder = prunedOrder
    }

    if (nextOrder.length === 0) {
      const fresh = createEmptyWorkspace()
      nextWorkspaces[fresh.id] = fresh
      nextOrder = [fresh.id]
      changed = true
    }

    if (!changed) return

    const activeId = nextWorkspaces[state.activeWorkspaceId]
      ? state.activeWorkspaceId
      : nextOrder[0]

    commit(
      projectWorkspace(
        {
          ...state,
          workspaces: nextWorkspaces,
          workspaceOrder: nextOrder,
          dismissedSessions: Array.from(dismissedSet),
          floatingPanes:
            nextFloatingPanes.length !== state.floatingPanes.length ||
            nextFloatingPanes.some((p, i) => p !== state.floatingPanes[i])
              ? normalizeFloatingZIndexes(nextFloatingPanes)
              : state.floatingPanes,
        },
        activeId,
      ),
      { skipSyncActive: true, skipServerSync: true },
    )
  },

  visibleSessionKeys(): Set<string> {
    const out = new Set<string>()
    if (state.mainMode !== 'workbench') return out
    const zoomed = normalizeZoom(state.root, state.zoomedGroupId)
    const groupIds = zoomed ? [zoomed] : listGroupIds(state.root)
    for (const gid of groupIds) {
      const g = state.groups[gid]
      if (!g || !g.activeTabId) continue
      const tab = state.tabs[g.activeTabId]
      if (tab && tab.kind === 'terminal') {
        out.add(`${tab.node_ip}/${tab.name}`)
      }
    }
    for (const flt of state.floatingPanes) {
      if (!flt.minimized && flt.tab.kind === 'terminal') {
        out.add(`${flt.tab.node_ip}/${flt.tab.name}`)
      }
    }
    return out
  },

  setMainMode(mode: MainShellMode): void {
    if (state.mainMode === mode) return
    commit({ ...state, mainMode: mode }, { skipSyncActive: true })
  },

  setLeftOpen(open: boolean): void {
    if (state.leftOpen === open) return
    commit({ ...state, leftOpen: open }, { skipSyncActive: true })
  },

  toggleLeft(): void {
    commit({ ...state, leftOpen: !state.leftOpen }, { skipSyncActive: true })
  },

  setLeftWidth(w: number, opts?: { persistNow?: boolean }): void {
    if (!Number.isFinite(w)) return
    const next = clamp(w, MIN_LEFT_WIDTH, MAX_LEFT_WIDTH)
    if (state.leftWidth === next) return
    commit(
      { ...state, leftWidth: next },
      { skipSyncActive: true, deferPersist: !opts?.persistNow },
    )
  },

  // ---- REX-42: 4-position chrome, density & Fill-with-program-colors ----

  setDockPosition(pos: DockPosition): void {
    if (!VALID_DOCKS.has(pos) || state.dockPosition === pos) return
    commit({ ...state, dockPosition: pos, leftOpen: true }, { skipSyncActive: true })
  },

  cycleDockPosition(): DockPosition {
    const order: DockPosition[] = ['left', 'top', 'right', 'bottom']
    const idx = order.indexOf(state.dockPosition)
    const next = order[(idx + 1) % order.length]
    this.setDockPosition(next)
    return next
  },

  setChromeVisibility(vis: ChromeVisibility): void {
    if (!VALID_VIS.has(vis) || state.chromeVisibility === vis) return
    commit(
      { ...state, chromeVisibility: vis, leftOpen: vis !== 'hidden' },
      { skipSyncActive: true },
    )
  },

  setPaneHeaderVisibility(vis: ChromeVisibility): void {
    if (!VALID_VIS.has(vis) || state.paneHeaderVisibility === vis) return
    commit({ ...state, paneHeaderVisibility: vis }, { skipSyncActive: true })
  },

  setDensity(density: LayoutDensity): void {
    if (!VALID_DENSITY.has(density) || state.density === density) return
    commit({ ...state, density }, { skipSyncActive: true })
  },

  setAutoBalance(on: boolean): void {
    if (state.autoBalance === on) return
    commit({ ...state, autoBalance: on }, { skipSyncActive: true })
  },

  setFillProgramColors(mode: FillProgramColorsMode): void {
    if (!VALID_FILL.has(mode) || state.fillProgramColors === mode) return
    commit({ ...state, fillProgramColors: mode }, { skipSyncActive: true })
  },

  setFillIncludeHeader(on: boolean): void {
    if (state.fillIncludeHeader === on) return
    commit({ ...state, fillIncludeHeader: on }, { skipSyncActive: true })
  },

  // ---- REX-50: Explicit Pause / Resume Host ----

  toggleHostPaused(nodeIp: string): boolean {
    if (!nodeIp) return false
    const exists = state.pausedHosts.includes(nodeIp)
    const nextPaused = !exists
    const next = exists
      ? state.pausedHosts.filter((ip) => ip !== nodeIp)
      : [...state.pausedHosts, nodeIp]
    commit({ ...state, pausedHosts: next }, { skipSyncActive: true })
    return nextPaused
  },

  isHostPaused(nodeIp: string): boolean {
    return state.pausedHosts.includes(nodeIp)
  },

  // ---- REX-43: Keyboard Split Auto, Directional Focus, Ratio Resize, Balance & Focus History ----

  splitAuto(groupId?: string, box?: { w: number; h: number }): string {
    const targetId = resolveGroupId(state, groupId)
    const w = box?.w || (typeof window !== 'undefined' ? window.innerWidth - state.leftWidth : 1200)
    const h = box?.h || (typeof window !== 'undefined' ? window.innerHeight : 800)
    const { rects } = computeGroupRects(state.root, 0, 0, Math.max(400, w), Math.max(300, h))
    const rect = rects.find((r) => r.groupId === targetId)
    const dir: SplitDir = rect ? (rect.w >= rect.h * 1.15 ? 'row' : 'col') : 'row'
    return this.splitGroup(targetId, dir)
  },

  focusDirection(
    dir: 'left' | 'right' | 'up' | 'down',
    box?: { w: number; h: number },
  ): string | null {
    const ids = listGroupIds(state.root)
    if (ids.length <= 1) return null
    const w = box?.w || (typeof window !== 'undefined' ? window.innerWidth : 1200)
    const h = box?.h || (typeof window !== 'undefined' ? window.innerHeight : 800)
    const { rects } = computeGroupRects(state.root, 0, 0, Math.max(400, w), Math.max(300, h))
    const curId = resolveGroupId(state)
    const cur = rects.find((r) => r.groupId === curId)
    if (!cur) return null
    const cx = cur.x + cur.w / 2
    const cy = cur.y + cur.h / 2

    let bestId: string | null = null
    let bestScore = Infinity

    for (const r of rects) {
      if (r.groupId === curId) continue
      const rx = r.x + r.w / 2
      const ry = r.y + r.h / 2
      const dx = rx - cx
      const dy = ry - cy
      let primary = 0
      let cross = 0
      if (dir === 'left') {
        if (dx >= -4) continue
        primary = -dx
        cross = Math.abs(dy)
      } else if (dir === 'right') {
        if (dx <= 4) continue
        primary = dx
        cross = Math.abs(dy)
      } else if (dir === 'up') {
        if (dy >= -4) continue
        primary = -dy
        cross = Math.abs(dx)
      } else {
        if (dy <= 4) continue
        primary = dy
        cross = Math.abs(dx)
      }
      const score = primary + cross * 2.2
      if (score < bestScore) {
        bestScore = score
        bestId = r.groupId
      }
    }

    if (bestId) {
      this.focusGroup(bestId)
    }
    return bestId
  },

  resizeFocusedSplit(dir: 'left' | 'right' | 'up' | 'down', step = 0.05): boolean {
    return this.resizeGroup({ direction: dir, delta: step })
  },

  resizeGroup(opts: {
    groupId?: string
    direction?: 'left' | 'right' | 'up' | 'down'
    delta?: number
    ratio?: number
  }): boolean {
    const targetId = resolveGroupId(state, opts.groupId)
    const wantDir: SplitDir | undefined = opts.direction
      ? opts.direction === 'left' || opts.direction === 'right'
        ? 'row'
        : 'col'
      : undefined
    const anc = findAncestorSplitForGroup(state.root, targetId, wantDir)
    if (!anc) return false

    if (typeof opts.ratio === 'number' && Number.isFinite(opts.ratio)) {
      const normalized = opts.ratio > 1 && opts.ratio <= 100 ? opts.ratio / 100 : opts.ratio
      const nextRatio = anc.inFirstBranch ? normalized : 1 - normalized
      this.setSplitRatio(anc.splitId, nextRatio, { manual: true, persistNow: true })
      return true
    }

    const rawDelta = typeof opts.delta === 'number' && Number.isFinite(opts.delta) ? opts.delta : 0.05
    const step = Math.abs(rawDelta) > 1 && Math.abs(rawDelta) <= 100 ? rawDelta / 100 : rawDelta
    const signedDelta = opts.direction
      ? (opts.direction === 'right' || opts.direction === 'down' ? 1 : -1) * Math.abs(step)
      : anc.inFirstBranch
        ? step
        : -step
    const nextRatio = anc.ratio + signedDelta
    this.setSplitRatio(anc.splitId, nextRatio, { manual: true, persistNow: true })
    return true
  },

  balanceSplits(opts?: { force?: boolean }): void {
    if (state.root.type === 'group') return
    commit({ ...state, root: balanceSplitTree(state.root, { force: opts?.force ?? true }) })
  },

  canNavigateBack(): boolean {
    return focusHistoryIdx > 0
  },

  canNavigateForward(): boolean {
    return focusHistoryIdx >= 0 && focusHistoryIdx < focusHistory.length - 1
  },

  navigateBack(): boolean {
    while (focusHistoryIdx > 0) {
      focusHistoryIdx -= 1
      const entry = focusHistory[focusHistoryIdx]
      const ws = state.workspaces[entry.workspaceId]
      if (!ws) continue
      suppressHistoryPush = true
      try {
        this.activateWorkspace(entry.workspaceId)
        if (state.groups[entry.groupId]) this.focusGroup(entry.groupId)
      } finally {
        suppressHistoryPush = false
      }
      return true
    }
    return false
  },

  navigateForward(): boolean {
    while (focusHistoryIdx < focusHistory.length - 1) {
      focusHistoryIdx += 1
      const entry = focusHistory[focusHistoryIdx]
      const ws = state.workspaces[entry.workspaceId]
      if (!ws) continue
      suppressHistoryPush = true
      try {
        this.activateWorkspace(entry.workspaceId)
        if (state.groups[entry.groupId]) this.focusGroup(entry.groupId)
      } finally {
        suppressHistoryPush = false
      }
      return true
    }
    return false
  },

  // ---- REX-46: Floating Panes & Corner Capsules ----

  floatGroup(groupId?: string): string | null {
    const targetId = resolveGroupId(state, groupId)
    const g = state.groups[targetId]
    if (!g || !g.activeTabId) return null
    const tab = state.tabs[g.activeTabId]
    if (!tab) return null
    const v21Sid = activeV21SessionId()

    const floatId = uid('flt')
    const rect = defaultFloatingRect(state.floatingPanes.length)
    const item: FloatingPaneItem = {
      id: floatId,
      tab: { ...tab },
      ...(v21Sid ? { v21SessionId: v21Sid } : {}),
      ...rect,
      minimized: false,
      corner: 'bottom-right',
      zIndex: FLOAT_Z_MAX,
    }
    floatingOriginWorkspaces.set(floatId, {
      workspaceId: state.activeWorkspaceId,
      groupId: targetId,
    })

    // Detach from split tree if multi-pane, otherwise leave workspace group empty so user can dock back
    const ids = listGroupIds(state.root)
    let nextRoot = state.root
    const nextGroups = { ...state.groups }
    const nextTabs = { ...state.tabs }
    delete nextTabs[tab.id]
    let nextFocused = state.focusedGroupId

    if (ids.length > 1) {
      const collapsed = removeGroupFromTree(state.root, targetId)
      if (collapsed) {
        nextRoot = state.autoBalance ? balanceSplitTree(collapsed, { force: false }) : collapsed
        delete nextGroups[targetId]
        const remaining = listGroupIds(nextRoot)
        nextFocused = state.focusedGroupId === targetId ? remaining[0] : state.focusedGroupId
      }
    } else {
      nextGroups[targetId] = { ...g, tabIds: [], activeTabId: null }
    }

    commit({
      ...state,
      root: nextRoot,
      groups: nextGroups,
      tabs: nextTabs,
      focusedGroupId: nextFocused,
      zoomedGroupId: normalizeZoom(nextRoot, state.zoomedGroupId === targetId ? null : state.zoomedGroupId),
      floatingPanes: normalizeFloatingZIndexes([...state.floatingPanes, item], floatId),
    })
    v21Driver?.syncFloatTab(v21Sid, tab, floatId, rect)
    return floatId
  },

  openFloatingTab(tabSpec: NewPaneTab): string {
    const tab = createTab(tabSpec)
    const floatId = uid('flt')
    const rect = defaultFloatingRect(state.floatingPanes.length)
    const item: FloatingPaneItem = {
      id: floatId,
      tab,
      ...rect,
      minimized: false,
      corner: 'bottom-right',
      zIndex: FLOAT_Z_MAX,
    }
    commit(
      { ...state, floatingPanes: normalizeFloatingZIndexes([...state.floatingPanes, item], floatId) },
      { skipSyncActive: true },
    )
    return floatId
  },

  updateFloatingPane(
    id: string,
    patch: Partial<Omit<FloatingPaneItem, 'id'>>,
    opts?: { persistNow?: boolean },
  ): void {
    const idx = state.floatingPanes.findIndex((p) => p.id === id)
    if (idx < 0) return
    const prev = state.floatingPanes[idx]
    const merged: FloatingPaneItem = { ...prev, ...patch }
    const clamped = clampFloatingRect({
      x: merged.x,
      y: merged.y,
      w: merged.w,
      h: merged.h,
    })
    const nextItem: FloatingPaneItem = {
      ...merged,
      ...clamped,
      zIndex: Math.max(FLOAT_Z_MIN, Math.min(FLOAT_Z_MAX, merged.zIndex)),
    }
    const next = [...state.floatingPanes]
    next[idx] = nextItem
    const isGeometryOnly =
      patch.minimized === undefined &&
      patch.corner === undefined &&
      patch.tab === undefined &&
      patch.zIndex === undefined
    const normalized = patch.zIndex !== undefined ? normalizeFloatingZIndexes(next) : next
    const geomChanged =
      nextItem.x !== prev.x ||
      nextItem.y !== prev.y ||
      nextItem.w !== prev.w ||
      nextItem.h !== prev.h
    commit(
      { ...state, floatingPanes: normalized },
      { skipSyncActive: true, deferPersist: isGeometryOnly && !opts?.persistNow },
    )
    if (geomChanged || (opts?.persistNow && isGeometryOnly)) {
      v21Driver?.syncFloatingBounds(nextItem, { immediate: opts?.persistNow })
    }
    if (patch.tab) {
      const nt = nextItem.tab
      const pt = prev.tab
      if (
        (nt.kind === 'browser' &&
          (pt.kind !== 'browser' || nt.url !== pt.url || nt.title !== pt.title)) ||
        (nt.kind === 'files' &&
          (pt.kind !== 'files' || nt.path !== pt.path || nt.selectedFile !== pt.selectedFile))
      ) {
        v21Driver?.syncTabConfig(nextItem.v21SessionId, nt)
      }
    }
  },

  clampAllFloatingPanes(): void {
    if (state.floatingPanes.length === 0) return
    let changed = false
    const next = state.floatingPanes.map((p) => {
      const clamped = clampFloatingRect({ x: p.x, y: p.y, w: p.w, h: p.h })
      if (clamped.x === p.x && clamped.y === p.y && clamped.w === p.w && clamped.h === p.h) {
        return p
      }
      changed = true
      return { ...p, ...clamped }
    })
    if (!changed) return
    commit({ ...state, floatingPanes: normalizeFloatingZIndexes(next) }, { skipSyncActive: true, deferPersist: true })
  },

  bringFloatingToFront(id: string): void {
    const idx = state.floatingPanes.findIndex((p) => p.id === id)
    if (idx < 0) return
    const item = state.floatingPanes[idx]
    const maxZ = state.floatingPanes.reduce((m, p) => Math.max(m, p.zIndex), FLOAT_Z_MIN)
    const alreadyTop =
      !item.minimized &&
      item.zIndex >= maxZ &&
      state.floatingPanes.filter((p) => p.zIndex === maxZ).length === 1 &&
      item.zIndex <= FLOAT_Z_MAX
    if (alreadyTop) return
    const next = state.floatingPanes.map((p) =>
      p.id === id ? { ...p, minimized: false, ...clampFloatingRect({ x: p.x, y: p.y, w: p.w, h: p.h }) } : p,
    )
    commit(
      { ...state, floatingPanes: normalizeFloatingZIndexes(next, id) },
      { skipSyncActive: true },
    )
    v21Driver?.syncFloatingRaise(item)
  },

  toggleMinimizeFloatingPane(id?: string): boolean {
    if (state.floatingPanes.length === 0) return false
    const target = id
      ? state.floatingPanes.find((p) => p.id === id)
      : [...state.floatingPanes].sort((a, b) => b.zIndex - a.zIndex)[0]
    if (!target) return false
    const nextMin = !target.minimized
    const next = state.floatingPanes.map((p) =>
      p.id === target.id
        ? {
            ...p,
            minimized: nextMin,
            ...(!nextMin ? clampFloatingRect({ x: p.x, y: p.y, w: p.w, h: p.h }) : {}),
          }
        : p,
    )
    commit(
      {
        ...state,
        floatingPanes: nextMin ? normalizeFloatingZIndexes(next) : normalizeFloatingZIndexes(next, target.id),
      },
      { skipSyncActive: true },
    )
    v21Driver?.syncFloatingState(target, nextMin)
    return true
  },

  dockFloatingPane(id: string): void {
    const item = state.floatingPanes.find((p) => p.id === id)
    if (!item) return
    const origin = floatingOriginWorkspaces.get(id)
    floatingOriginWorkspaces.delete(id)
    const nextFloating = normalizeFloatingZIndexes(state.floatingPanes.filter((p) => p.id !== id))

    let baseState = state
    if (
      state.mainMode === 'overview' &&
      origin?.workspaceId &&
      state.workspaces[origin.workspaceId] &&
      origin.workspaceId !== state.activeWorkspaceId
    ) {
      const curWs = state.workspaces[state.activeWorkspaceId]
      const flushedWs = curWs
        ? {
            ...state.workspaces,
            [curWs.id]: {
              ...curWs,
              layout: {
                root: state.root,
                groups: state.groups,
                tabs: state.tabs,
                focusedGroupId: state.focusedGroupId,
                zoomedGroupId: state.zoomedGroupId,
              },
            },
          }
        : state.workspaces
      baseState = projectWorkspace({ ...state, workspaces: flushedWs }, origin.workspaceId)
    }

    const activeGid =
      origin &&
      origin.workspaceId === baseState.activeWorkspaceId &&
      baseState.groups[origin.groupId] &&
      hasGroup(baseState.root, origin.groupId)
        ? origin.groupId
        : resolveGroupId(baseState)
    const activeGroup = baseState.groups[activeGid]
    const tabId = baseState.tabs[item.tab.id] ? uid('t') : item.tab.id
    const dockedTab: PaneTab = { ...item.tab, id: tabId }
    const nextDismissed =
      dockedTab.kind === 'terminal'
        ? baseState.dismissedSessions.filter((k) => k !== `${dockedTab.node_ip}/${dockedTab.name}`)
        : baseState.dismissedSessions

    if (activeGroup && activeGroup.tabIds.length === 0) {
      commit({
        ...baseState,
        groups: {
          ...baseState.groups,
          [activeGid]: { ...activeGroup, tabIds: [dockedTab.id], activeTabId: dockedTab.id },
        },
        tabs: { ...baseState.tabs, [dockedTab.id]: dockedTab },
        focusedGroupId: activeGid,
        zoomedGroupId:
          baseState.zoomedGroupId && baseState.zoomedGroupId !== activeGid
            ? null
            : baseState.zoomedGroupId,
        floatingPanes: nextFloating,
        dismissedSessions: nextDismissed,
        mainMode: 'workbench',
      })
      return
    }

    const newGroupId = uid('g')
    const anchorTab = groupActiveTab(baseState.groups, baseState.tabs, activeGid)
    const targetWs = baseState.workspaces[baseState.activeWorkspaceId]
    const inserted = insertGroupSplit(baseState.root, activeGid, 'row', 'after', newGroupId, uid('s'))
    if (inserted) {
      const nextRoot = baseState.autoBalance ? balanceSplitTree(inserted, { force: false }) : inserted
      commit({
        ...baseState,
        root: nextRoot,
        groups: {
          ...baseState.groups,
          [newGroupId]: { id: newGroupId, tabIds: [dockedTab.id], activeTabId: dockedTab.id },
        },
        tabs: { ...baseState.tabs, [dockedTab.id]: dockedTab },
        focusedGroupId: newGroupId,
        zoomedGroupId: null,
        floatingPanes: nextFloating,
        dismissedSessions: nextDismissed,
        mainMode: 'workbench',
      })
      v21Driver?.syncDockFloating(item, targetWs?.v21SessionId, anchorTab)
      return
    }

    // Fallback: replace empty/single slot if tree insertion couldn't locate activeGid
    if (activeGroup) {
      const nextTabs = { ...baseState.tabs, [dockedTab.id]: dockedTab }
      commit({
        ...baseState,
        groups: {
          ...baseState.groups,
          [activeGid]: { ...activeGroup, tabIds: [dockedTab.id], activeTabId: dockedTab.id },
        },
        tabs: nextTabs,
        focusedGroupId: activeGid,
        zoomedGroupId: null,
        floatingPanes: nextFloating,
        dismissedSessions: nextDismissed,
        mainMode: 'workbench',
      })
    }
  },

  closeFloatingPane(id: string): void {
    const item = state.floatingPanes.find((p) => p.id === id)
    if (!item) return
    floatingOriginWorkspaces.delete(id)
    const nextFloating = normalizeFloatingZIndexes(state.floatingPanes.filter((p) => p.id !== id))
    const nextDismissed = computeNextDismissedSessions(
      [item.tab],
      state.dismissedSessions,
      state.workspaces,
      nextFloating,
      state.activeWorkspaceId,
      state.tabs,
    )
    commit(
      { ...state, floatingPanes: nextFloating, dismissedSessions: nextDismissed },
      { skipSyncActive: true },
    )
    cleanupClosedEphemeralTabs([item.tab], state.workspaces, state.activeWorkspaceId, state.tabs, nextFloating)
    v21Driver?.syncCloseFloating(item)
  },

  // ---- Bidirectional /api/v2/layout Sync ----

  applyRemoteLayoutSync(
    payload: LayoutSyncPayload | null | undefined,
    revision: number,
    originClientId?: string,
  ): void {
    if (!payload || typeof payload !== 'object') return
    const myId = kws.clientId()
    if (originClientId && myId && originClientId === myId) {
      layoutRevision = Math.max(layoutRevision, revision)
      return
    }
    if (revision > 0 && revision <= layoutRevision) return
    // ALWAYS cancel any pending debounced layoutSyncTimer so stale local state can never
    // clobber or echo back over the server's newer layout revision!
    if (layoutSyncTimer) {
      clearTimeout(layoutSyncTimer)
      layoutSyncTimer = null
    }
    layoutRevision = Math.max(layoutRevision, revision)
    try {
      const now = Date.now()
      const isRemotePush = Boolean(originClientId && (!myId || originClientId !== myId))
      const nextPatch: Partial<PaneState> = {}
      if (payload.workspaces && typeof payload.workspaces === 'object') {
        let maxNum = seq
        const bump = (id: string) => {
          const m = /(\d+)$/.exec(id)
          if (m) {
            const n = parseInt(m[1], 10)
            if (n > maxNum) maxNum = n
          }
        }
        const hydrated = sanitizeWorkspacesPayload(
          payload.workspaces,
          payload.workspaceOrder,
          payload.activeWorkspaceId,
          bump,
        )
        if (hydrated) {
          seq = Math.max(seq, maxNum + 1)
          // Preserve live local tab metadata (label/node/provider/runtime/cwd/window/pane)
          // when server-generated layout ops omit optional UI fields, avoiding unnecessary TerminalView resets.
          const localTabBySession = new Map<string, TerminalPaneTab>()
          for (const ws of Object.values(state.workspaces)) {
            const wsTabs = ws.id === state.activeWorkspaceId ? state.tabs : ws.layout.tabs
            for (const t of Object.values(wsTabs)) {
              if (t.kind === 'terminal') {
                const k = `${t.node_ip}/${t.name}`
                if (!localTabBySession.has(k)) localTabBySession.set(k, t)
              }
            }
          }
          const newlyAddedSessionKeys = new Set<string>()
          for (const ws of Object.values(hydrated.workspaces)) {
            const recentWs = Math.abs(now - ws.updatedAt) < 20_000
            for (const [tid, tab] of Object.entries(ws.layout.tabs)) {
              if (tab.kind !== 'terminal') continue
              const key = `${tab.node_ip}/${tab.name}`
              const prev = localTabBySession.get(key)
              // Protect CLI/remote-added session tabs not yet visible in our latest roster scan
              // so an in-flight stale `roster_update` never prunes freshly created CLI panes!
              if (!lastRosterSessionKeys.has(key) && (isRemotePush || !prev || recentWs)) {
                protectedSessions.set(key, Math.max(protectedSessions.get(key) ?? 0, now + 20_000))
              }
              if (!prev) {
                newlyAddedSessionKeys.add(key)
                continue
              }
              ws.layout.tabs[tid] = {
                ...tab,
                kind: 'terminal',
                label: tab.label ?? prev.label,
                node: tab.node ?? prev.node,
                provider: tab.provider ?? prev.provider,
                runtime: tab.runtime ?? prev.runtime,
                cwd: tab.cwd ?? prev.cwd,
                window: tab.window ?? prev.window,
                pane: tab.pane ?? prev.pane,
                ephemeral: tab.ephemeral ?? prev.ephemeral,
              }
            }
          }
          if (newlyAddedSessionKeys.size > 0) {
            nextPatch.dismissedSessions = state.dismissedSessions.filter(
              (k) => !newlyAddedSessionKeys.has(k),
            )
          }
          const activeWs = hydrated.workspaces[hydrated.activeWorkspaceId]
          nextPatch.workspaces = hydrated.workspaces
          nextPatch.workspaceOrder = hydrated.workspaceOrder
          nextPatch.activeWorkspaceId = hydrated.activeWorkspaceId
          nextPatch.root = activeWs.layout.root
          nextPatch.groups = activeWs.layout.groups
          nextPatch.tabs = activeWs.layout.tabs
          nextPatch.focusedGroupId = activeWs.layout.focusedGroupId
          nextPatch.zoomedGroupId = activeWs.layout.zoomedGroupId
          const hasActiveContent =
            Object.keys(activeWs.layout.tabs).length > 0 ||
            listGroupIds(activeWs.layout.root).length > 1 ||
            Boolean(activeWs.title) ||
            hydrated.workspaceOrder.length > 1
          if (isRemotePush && state.mainMode === 'overview' && hasActiveContent) {
            nextPatch.mainMode = 'workbench'
          }
        }
      }
      if (payload.dockPosition && VALID_DOCKS.has(payload.dockPosition)) {
        nextPatch.dockPosition = payload.dockPosition
      }
      if (payload.chromeVisibility && VALID_VIS.has(payload.chromeVisibility)) {
        nextPatch.chromeVisibility = payload.chromeVisibility
      }
      if (payload.paneHeaderVisibility && VALID_VIS.has(payload.paneHeaderVisibility)) {
        nextPatch.paneHeaderVisibility = payload.paneHeaderVisibility
      }
      if (payload.density && VALID_DENSITY.has(payload.density)) {
        nextPatch.density = payload.density
      }
      if (payload.fillProgramColors && VALID_FILL.has(payload.fillProgramColors)) {
        nextPatch.fillProgramColors = payload.fillProgramColors
      }
      if (typeof payload.fillIncludeHeader === 'boolean') {
        nextPatch.fillIncludeHeader = payload.fillIncludeHeader
      }
      if (Array.isArray(payload.pausedHosts)) {
        nextPatch.pausedHosts = payload.pausedHosts.filter((x): x is string => typeof x === 'string')
      }
      if (typeof payload.themeId === 'string' && payload.themeId) {
        if (themeIdGet() !== payload.themeId) {
          themeIdSet(payload.themeId)
          broadcastTerminalSettings()
        }
      }
      if (payload.keybindings && typeof payload.keybindings === 'object' && !Array.isArray(payload.keybindings)) {
        const cleanBindings: Record<string, string> = {}
        for (const [k, v] of Object.entries(payload.keybindings)) {
          if (typeof v === 'string') cleanBindings[k] = v
        }
        keybindingsStore.setServerOverrides(cleanBindings)
      }
      if (Object.keys(nextPatch).length > 0) {
        commit({ ...state, ...nextPatch }, { skipSyncActive: true, skipServerSync: true })
      }
    } catch {
      /* ignore malformed remote layout payload */
    }
  },

  // ---- v2.1 SessionView Reconciliation & Zero-Remount Block Config Patch ----

  setV21LayoutDriver(driver: V21LayoutDriver | null): void {
    v21Driver = driver
  },

  stampTabBlockId(tabId: string, blockId: string): void {
    if (!tabId || !blockId) return
    let changed = false
    const patchTab = (t: PaneTab): PaneTab => {
      if (t.id !== tabId || t.kind === 'overview' || t.blockId === blockId) return t
      changed = true
      return { ...t, blockId }
    }
    const nextTabs: Record<string, PaneTab> = {}
    for (const [tid, t] of Object.entries(state.tabs)) {
      nextTabs[tid] = patchTab(t)
    }
    const nextWorkspaces: Record<string, Workspace> = {}
    for (const [wid, ws] of Object.entries(state.workspaces)) {
      if (wid === state.activeWorkspaceId) {
        nextWorkspaces[wid] = { ...ws, layout: { ...ws.layout, tabs: nextTabs } }
      } else {
        const wsTabs: Record<string, PaneTab> = {}
        let wsChanged = false
        for (const [tid, t] of Object.entries(ws.layout.tabs)) {
          const nt = patchTab(t)
          if (nt !== t) wsChanged = true
          wsTabs[tid] = nt
        }
        nextWorkspaces[wid] = wsChanged ? { ...ws, layout: { ...ws.layout, tabs: wsTabs } } : ws
      }
    }
    const nextFloating = state.floatingPanes.map((p) => {
      const nt = patchTab(p.tab)
      return nt !== p.tab ? { ...p, tab: nt } : p
    })
    if (!changed) return
    commit(
      { ...state, tabs: nextTabs, workspaces: nextWorkspaces, floatingPanes: nextFloating },
      { skipSyncActive: true, skipServerSync: true },
    )
  },

  stampFloatingLayerId(floatingId: string, layerId: string, sessionId: string): void {
    if (!floatingId || !layerId) return
    const idx = state.floatingPanes.findIndex((p) => p.id === floatingId)
    if (idx < 0) return
    const prev = state.floatingPanes[idx]
    if (prev.v21LayerId === layerId && prev.v21SessionId === sessionId) return
    const nextFloating = [...state.floatingPanes]
    nextFloating[idx] = { ...prev, v21LayerId: layerId, v21SessionId: sessionId }
    commit({ ...state, floatingPanes: nextFloating }, { skipSyncActive: true, skipServerSync: true })
  },

  reconcileSessionView(
    view: V21SessionView | null | undefined,
    roster: Roster | null,
    opts?: { applyFocus?: boolean; isBootstrap?: boolean; prevFocus?: V21FocusSnapshot | null },
  ): { applied: boolean; matchedBlockIds: string[] } {
    if (!view || !view.session_id) {
      return { applied: false, matchedBlockIds: [] }
    }
    const res = reconcileSessionViewPure(state, view, roster, {
      applyFocus: opts?.applyFocus === true,
      isBootstrap: opts?.isBootstrap === true,
      prevFocus: opts?.prevFocus,
      viewport: viewportBounds(),
      allocateId: uid,
    })
    if (!res.changed) {
      return { applied: false, matchedBlockIds: res.matchedBlockIds }
    }
    const now = Date.now()
    for (const key of res.addedTerminalKeys) {
      if (!lastRosterSessionKeys.has(key)) {
        protectedSessions.set(key, Math.max(protectedSessions.get(key) ?? 0, now + 20_000))
      }
    }
    commit(res.state, { skipSyncActive: true, skipServerSync: true })
    return { applied: true, matchedBlockIds: res.matchedBlockIds }
  },

  removeSession(sessionId: string): boolean {
    if (!sessionId) return false
    const res = removeSessionFromPaneStatePure(state, sessionId, {
      viewport: viewportBounds(),
      allocateId: uid,
    })
    if (!res.changed) return false
    commit(res.state, { skipSyncActive: true, skipServerSync: true })
    return true
  },

  patchBlockConfig(
    blockId: string,
    panelConfig: Record<string, unknown> | null | undefined,
  ): boolean {
    const res = patchBlockConfigPure(state, blockId, panelConfig)
    if (!res.changed) return false
    commit(res.state, { skipSyncActive: true, skipServerSync: true })
    return true
  },

  // ---- Authoritative Server Split Tree Broadcast (`{"t":"layout_tree","tree":...}`) ----
  applyServerLayoutTree(
    tree: ServerLayoutTree | null | undefined,
    roster: Roster | null,
  ): { applied: boolean; focusedBlock: string | null; zoomedBlock: string | null } {
    if (!tree || !tree.root) {
      return { applied: false, focusedBlock: null, zoomedBlock: null }
    }
    if (tree.revision > 0 && tree.revision <= serverLayoutTreeRevision) {
      return { applied: false, focusedBlock: tree.focused_block ?? null, zoomedBlock: tree.zoomed_block ?? null }
    }
    serverLayoutTreeRevision = Math.max(serverLayoutTreeRevision, tree.revision || 0)

    const prefix = roster?.prefix || 'kore-'
    const labels = roster?.labels || emptyLabels
    const nodes = buildNodes(roster?.nodes || [])
    const selfIp =
      roster?.nodes?.find((n) => n.self)?.node_ip ||
      roster?.nodes?.[0]?.node_ip ||
      '127.0.0.1'

    const rosterByName = new Map<string, Session>()
    for (const s of roster?.sessions || []) {
      rosterByName.set(s.name, s)
      const bare = stripPrefix(s.name, prefix)
      if (!rosterByName.has(bare)) rosterByName.set(bare, s)
    }

    // Reuse existing TerminalPaneTabs (and their active-workspace group IDs) so live xterm instances stay mounted
    const existingTabByBlock = new Map<string, TerminalPaneTab>()
    const existingGroupByTabId = new Map<string, string>()
    for (const [gid, g] of Object.entries(state.groups)) {
      for (const tid of g.tabIds) existingGroupByTabId.set(tid, gid)
    }
    for (const ws of Object.values(state.workspaces)) {
      const wsTabs = ws.id === state.activeWorkspaceId ? state.tabs : ws.layout.tabs
      for (const t of Object.values(wsTabs)) {
        if (t.kind !== 'terminal') continue
        if (!existingTabByBlock.has(t.name)) existingTabByBlock.set(t.name, t)
        const bare = stripPrefix(t.name, prefix)
        if (!existingTabByBlock.has(bare)) existingTabByBlock.set(bare, t)
      }
    }

    const nextGroups: Record<string, TabGroup> = {}
    const nextTabs: Record<string, PaneTab> = {}
    const blockToGroupId = new Map<string, string>()
    const usedGroupIds = new Set<string>()
    const now = Date.now()
    const addedKeys = new Set<string>()

    const buildNode = (node: ServerSplitNode): PaneSplitNode => {
      if (node.type === 'leaf') {
        const blockId = node.block_id
        const bareId = stripPrefix(blockId, prefix)
        const live = rosterByName.get(blockId) || rosterByName.get(bareId)
        const existing = existingTabByBlock.get(blockId) || existingTabByBlock.get(bareId)
        const tab: TerminalPaneTab = existing
          ? {
              ...existing,
              writable: live ? live.writable : existing.writable,
              label: live ? sessName(live, labels, prefix) : existing.label,
              node: live ? nodeNameOf(live.node_ip, nodes, labels) : existing.node,
              provider: live ? effectiveSessionProvider(live) : existing.provider,
              runtime: live?.runtime || existing.runtime || 'native-pty',
              cwd: live ? normalizeProjectPath(live.live_cwd || live.cwd || existing.cwd || '~') : existing.cwd,
            }
          : {
              id: uid('t'),
              kind: 'terminal',
              node_ip: live?.node_ip || selfIp,
              name: live?.name || blockId,
              writable: live ? live.writable : true,
              label: live ? sessName(live, labels, prefix) : bareId,
              node: nodeNameOf(live?.node_ip || selfIp, nodes, labels),
              provider: live ? effectiveSessionProvider(live) : 'shell',
              runtime: live?.runtime || 'native-pty',
              cwd: normalizeProjectPath(live?.live_cwd || live?.cwd || '~'),
            }
        const sessKeyStr = `${tab.node_ip}/${tab.name}`
        if (!lastRosterSessionKeys.has(sessKeyStr)) {
          protectedSessions.set(sessKeyStr, Math.max(protectedSessions.get(sessKeyStr) ?? 0, now + 20_000))
        }
        addedKeys.add(sessKeyStr)
        nextTabs[tab.id] = tab
        const preferredGid = existingGroupByTabId.get(tab.id)
        const gid = preferredGid && !usedGroupIds.has(preferredGid) ? preferredGid : uid('g')
        usedGroupIds.add(gid)
        nextGroups[gid] = { id: gid, tabIds: [tab.id], activeTabId: tab.id }
        blockToGroupId.set(blockId, gid)
        blockToGroupId.set(bareId, gid)
        blockToGroupId.set(tab.name, gid)
        return { type: 'group', groupId: gid }
      }
      return {
        type: 'split',
        id: node.id || uid('s'),
        dir: node.dir === 'col' ? 'col' : 'row',
        ratio: clamp(typeof node.ratio === 'number' && Number.isFinite(node.ratio) ? node.ratio : 0.5, 0.1, 0.9),
        manualRatio: true,
        a: buildNode(node.a),
        b: buildNode(node.b),
      }
    }

    const nextRoot = buildNode(tree.root)
    const groupList = listGroupIds(nextRoot)
    const focusedGid =
      (tree.focused_block &&
        (blockToGroupId.get(tree.focused_block) ||
          blockToGroupId.get(stripPrefix(tree.focused_block, prefix)))) ||
      groupList[0]
    const zoomedGidRaw =
      (tree.zoomed_block &&
        (blockToGroupId.get(tree.zoomed_block) ||
          blockToGroupId.get(stripPrefix(tree.zoomed_block, prefix)))) ||
      null
    const nextZoomed = normalizeZoom(nextRoot, zoomedGidRaw)

    commit(
      {
        ...state,
        root: nextRoot,
        groups: nextGroups,
        tabs: nextTabs,
        focusedGroupId: focusedGid,
        zoomedGroupId: nextZoomed,
        dismissedSessions: state.dismissedSessions.filter((k) => !addedKeys.has(k)),
        mainMode: 'workbench',
      },
      { skipServerSync: true },
    )
    return {
      applied: true,
      focusedBlock: tree.focused_block ?? null,
      zoomedBlock: tree.zoomed_block ?? null,
    }
  },
}

export function usePaneVersion(): number {
  return useSyncExternalStore(subscribe, () => version, () => version)
}

export function usePaneState(): PaneState {
  return useSyncExternalStore(subscribe, () => state, () => state)
}

// Keep floating panes inside viewport on window resize and flush debounced drag writes on pointerup / unload.
if (typeof window !== 'undefined') {
  let resizeClampTimer: ReturnType<typeof setTimeout> | null = null
  window.addEventListener(
    'resize',
    () => {
      if (resizeClampTimer) clearTimeout(resizeClampTimer)
      resizeClampTimer = setTimeout(() => {
        resizeClampTimer = null
        paneStore.clampAllFloatingPanes()
      }, 80)
    },
    { passive: true },
  )
  window.addEventListener('pointerup', flushPendingPersist, { passive: true })
  window.addEventListener('pointercancel', flushPendingPersist, { passive: true })
  window.addEventListener('beforeunload', flushPendingPersist)
}
