import { useSyncExternalStore } from 'react'
import { kPost } from '@/lib/api'
import { nodeName as nodeNameOf, sessName, stripPrefix, type NodeView } from '@/lib/kore'
import { normalizeProjectPath } from '@/lib/projects'
import { isTerminalOnlyProvider } from '@/lib/runtime/client-runtime'
import {
  getLastSessionView,
  getSessionPref,
  sessionPrefKey,
  setLastSessionView,
  setSessionPref,
} from '@/lib/session-prefs'
import { normUrl } from '@/lib/wm/web'
import type { Labels, Session } from '@/lib/types'
import {
  collectGroupIds,
  hasGroup,
  insertGroupSplit,
  listGroupIds,
  removeGroupFromTree,
  updateSplitRatio,
} from './tree'
import type {
  ChatPaneTab,
  DropZone,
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
  }
}

function sanitizeTab(raw: unknown): PaneTab | null {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return null
  const r = raw as Record<string, unknown>
  if (typeof r.id !== 'string' || !r.id) return null
  switch (r.kind) {
    case 'chat':
      if (typeof r.node_ip !== 'string' || typeof r.name !== 'string') return null
      return {
        id: r.id,
        kind: 'chat',
        node_ip: r.node_ip,
        name: r.name,
        label: typeof r.label === 'string' ? r.label : undefined,
        node: typeof r.node === 'string' ? r.node : undefined,
        provider: typeof r.provider === 'string' ? r.provider : undefined,
        runtime: typeof r.runtime === 'string' ? r.runtime : undefined,
        writable: r.writable !== false,
        pane: typeof r.pane === 'string' ? r.pane : undefined,
        cwd: typeof r.cwd === 'string' ? r.cwd : undefined,
      }
    case 'terminal':
      if (typeof r.node_ip !== 'string' || typeof r.name !== 'string') return null
      return {
        id: r.id,
        kind: 'terminal',
        node_ip: r.node_ip,
        name: r.name,
        label: typeof r.label === 'string' ? r.label : undefined,
        node: typeof r.node === 'string' ? r.node : undefined,
        provider: typeof r.provider === 'string' ? r.provider : undefined,
        runtime: typeof r.runtime === 'string' ? r.runtime : undefined,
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
        url: typeof r.url === 'string' ? r.url : '',
        title: typeof r.title === 'string' ? r.title : undefined,
      }
    case 'files':
      if (typeof r.node_ip !== 'string' || typeof r.root !== 'string') return null
      return {
        id: r.id,
        kind: 'files',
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
      return { type: 'split', id, dir: r.dir, ratio, a, b }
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

  return {
    root,
    groups,
    tabs,
    focusedGroupId,
    zoomedGroupId: null,
  }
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
        const rawWs =
          d.workspaces && typeof d.workspaces === 'object' && !Array.isArray(d.workspaces)
            ? (d.workspaces as Record<string, unknown>)
            : {}
        const workspaces: Record<string, Workspace> = {}
        const workspaceOrder: string[] = []
        const rawOrder = Array.isArray(d.workspaceOrder) ? d.workspaceOrder : Object.keys(rawWs)
        for (const wid of rawOrder) {
          if (typeof wid !== 'string' || !wid || workspaces[wid]) continue
          const w = rawWs[wid] as Record<string, unknown> | undefined
          if (!w || typeof w !== 'object') continue
          const layout = sanitizeLayout(w.layout, bump)
          if (!layout) continue
          bump(wid)
          workspaces[wid] = {
            id: wid,
            title: typeof w.title === 'string' && w.title.trim() ? w.title.trim() : undefined,
            node_ip: typeof w.node_ip === 'string' ? w.node_ip : '',
            cwd: normalizeProjectPath(typeof w.cwd === 'string' ? w.cwd : '~'),
            pinned: w.pinned === true ? true : undefined,
            layout,
            createdAt: typeof w.createdAt === 'number' ? w.createdAt : Date.now(),
            updatedAt: typeof w.updatedAt === 'number' ? w.updatedAt : Date.now(),
          }
          workspaceOrder.push(wid)
        }
        seq = maxNum + 1
        if (workspaceOrder.length > 0) {
          const activeId =
            typeof d.activeWorkspaceId === 'string' && workspaces[d.activeWorkspaceId]
              ? d.activeWorkspaceId
              : workspaceOrder[0]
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
          (t) => t.kind === 'chat' || t.kind === 'terminal' || t.kind === 'files',
        )
        const node_ip = firstTab && 'node_ip' in firstTab ? firstTab.node_ip : ''
        const cwd =
          firstTab && (firstTab.kind === 'chat' || firstTab.kind === 'terminal')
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

function save() {
  try {
    localStorage.setItem(STORAGE_KEY, JSON.stringify(state))
  } catch {
    /* ignore storage quota / private mode errors */
  }
}

function projectWorkspace(next: PaneState, wsId: string): PaneState {
  const ws = next.workspaces[wsId]
  if (!ws) return next
  return {
    ...next,
    ...ws.layout,
    activeWorkspaceId: wsId,
  }
}

function commit(next: PaneState, opts?: { skipSyncActive?: boolean }) {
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
          (t) => t.kind === 'chat' || t.kind === 'terminal' || t.kind === 'files',
        )
        if (first && 'node_ip' in first) nextNodeIp = first.node_ip
      }
      if (!nextCwd || nextCwd === '~') {
        const first = Object.values(syncedLayout.tabs).find(
          (t) =>
            ((t.kind === 'chat' || t.kind === 'terminal') && t.cwd && t.cwd !== '~') ||
            (t.kind === 'files' && t.path),
        )
        if (first && (first.kind === 'chat' || first.kind === 'terminal') && first.cwd) {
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
  state = final
  version++
  save()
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
    (spec.kind === 'chat' || spec.kind === 'terminal') &&
    (existing.kind === 'chat' || existing.kind === 'terminal')
  ) {
    return existing.node_ip === spec.node_ip && existing.name === spec.name
  }
  if (existing.kind !== spec.kind) return false
  switch (spec.kind) {
    case 'chat':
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

function findSessionAcrossWorkspaces(
  s: PaneState,
  nodeIp: string,
  name: string,
): { workspaceId: string; groupId: string; tabId: string; tab: ChatPaneTab | TerminalPaneTab } | null {
  // Prefer active workspace first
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
        if (t && (t.kind === 'chat' || t.kind === 'terminal') && t.node_ip === nodeIp && t.name === name) {
          return { workspaceId: wid, groupId: gid, tabId: tid, tab: t }
        }
      }
    }
  }
  return null
}

function collectAllOpenSessionKeys(
  workspaces: Record<string, Workspace>,
  overrideActiveId?: string,
  overrideActiveTabs?: Record<string, PaneTab>,
): Set<string> {
  const out = new Set<string>()
  for (const ws of Object.values(workspaces)) {
    const tabs = ws.id === overrideActiveId && overrideActiveTabs ? overrideActiveTabs : ws.layout.tabs
    for (const t of Object.values(tabs)) {
      if (t.kind === 'chat' || t.kind === 'terminal') {
        out.add(`${t.node_ip}/${t.name}`)
      }
    }
  }
  return out
}

function cleanupClosedEphemeralTabs(
  removed: PaneTab[],
  workspaces: Record<string, Workspace>,
  overrideActiveId?: string,
  overrideActiveTabs?: Record<string, PaneTab>,
): void {
  const stillOpen = collectAllOpenSessionKeys(workspaces, overrideActiveId, overrideActiveTabs)
  const killed = new Set<string>()
  for (const t of removed) {
    if (t.kind !== 'terminal' || !t.ephemeral) continue
    const key = `${t.node_ip}/${t.name}`
    if (stillOpen.has(key) || killed.has(key)) continue
    killed.add(key)
    protectedSessions.delete(key)
    void kPost('stop', { node_ip: t.node_ip, name: t.name }).catch(() => {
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
      (tabList[0].kind === 'chat' || tabList[0].kind === 'terminal') &&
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
    case 'chat':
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
    case 'chat':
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
    panes.find((t) => t.kind === 'chat') ||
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

  contextSessionTab(excludeGroupId?: string): ChatPaneTab | TerminalPaneTab | null {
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
      if (active && (active.kind === 'chat' || active.kind === 'terminal')) {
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
      tabSpec.kind === 'chat' || tabSpec.kind === 'terminal'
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
  },

  closeWorkspace(workspaceId: string): void {
    const ws = state.workspaces[workspaceId]
    if (!ws) return
    const removedTabs = Object.values(
      workspaceId === state.activeWorkspaceId ? state.tabs : ws.layout.tabs,
    )
    const dismissed = new Set(state.dismissedSessions)
    for (const t of removedTabs) {
      if ((t.kind === 'chat' || t.kind === 'terminal') && !(t.kind === 'terminal' && t.ephemeral)) {
        dismissed.add(`${t.node_ip}/${t.name}`)
      }
    }

    const nextWorkspaces = { ...state.workspaces }
    delete nextWorkspaces[workspaceId]
    const nextOrder = state.workspaceOrder.filter((id) => id !== workspaceId && nextWorkspaces[id])

    if (nextOrder.length === 0) {
      const fresh = createEmptyWorkspace()
      const finalWs = { [fresh.id]: fresh }
      commit(
        projectWorkspace(
          {
            ...state,
            workspaces: finalWs,
            workspaceOrder: [fresh.id],
            dismissedSessions: Array.from(dismissed),
            mainMode: 'overview',
          },
          fresh.id,
        ),
        { skipSyncActive: true },
      )
      cleanupClosedEphemeralTabs(removedTabs, finalWs)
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
          dismissedSessions: Array.from(dismissed),
        },
        nextActiveId,
      ),
      { skipSyncActive: true },
    )
    cleanupClosedEphemeralTabs(removedTabs, nextWorkspaces)
  },

  // ---- Pane operations inside the active workspace ----

  focusGroup(groupId: string): void {
    if (!state.groups[groupId] || !hasGroup(state.root, groupId)) return
    if (state.focusedGroupId === groupId) return
    commit({ ...state, focusedGroupId: groupId })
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
    opts?: { groupId?: string; split?: 'right' | 'down' | 'left' | 'up'; dedupe?: boolean },
  ): string {
    const targetGroupId = resolveGroupId(state, opts?.groupId)
    const dedupe = opts?.dedupe ?? true

    if (!opts?.split && dedupe) {
      const hit = findHitInLayout(state, tabSpec)
      if (hit) {
        const g = state.groups[hit.groupId]
        const prevTab = state.tabs[hit.tabId]
        let nextTabs = state.tabs
        if (
          prevTab &&
          (prevTab.kind === 'chat' || prevTab.kind === 'terminal') &&
          (tabSpec.kind === 'chat' || tabSpec.kind === 'terminal')
        ) {
          const base = {
            id: prevTab.id,
            node_ip: prevTab.node_ip,
            name: prevTab.name,
            writable: tabSpec.writable,
            label: tabSpec.label ?? prevTab.label,
            node: tabSpec.node ?? prevTab.node,
            provider: tabSpec.provider ?? prevTab.provider,
            runtime: tabSpec.runtime ?? prevTab.runtime,
            cwd: tabSpec.cwd ?? prevTab.cwd,
          }
          const merged: PaneTab =
            tabSpec.kind === 'chat'
              ? { ...base, kind: 'chat', pane: prevTab.kind === 'chat' ? prevTab.pane : undefined }
              : {
                  ...base,
                  kind: 'terminal',
                  window: prevTab.kind === 'terminal' ? prevTab.window : undefined,
                  pane: prevTab.kind === 'terminal' ? prevTab.pane : undefined,
                  ephemeral: tabSpec.ephemeral ?? (prevTab.kind === 'terminal' ? prevTab.ephemeral : undefined),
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
          focusedGroupId: hit.groupId,
          zoomedGroupId:
            state.zoomedGroupId && state.zoomedGroupId !== hit.groupId ? null : state.zoomedGroupId,
          mainMode: 'workbench',
        })
        return hit.tabId
      }
    }

    const tab = createTab(tabSpec)
    let nextWorkspaces = state.workspaces
    let nextOrder = state.workspaceOrder
    if (tabSpec.kind === 'chat' || tabSpec.kind === 'terminal') {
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
      const newGroupId = uid('g')
      const nextRoot = insertGroupSplit(state.root, targetGroupId, dir, place, newGroupId, uid('s'))
      if (nextRoot) {
        const newGroup: TabGroup = { id: newGroupId, tabIds: [tab.id], activeTabId: tab.id }
        commit({
          ...state,
          workspaces: nextWorkspaces,
          workspaceOrder: nextOrder,
          root: nextRoot,
          groups: { ...state.groups, [newGroupId]: newGroup },
          tabs: { ...state.tabs, [tab.id]: tab },
          focusedGroupId: newGroupId,
          zoomedGroupId: null,
          mainMode: 'workbench',
        })
        return tab.id
      }
    }

    // Single-slot pane replacement (no multi-tab clutter!)
    const targetGroup = state.groups[targetGroupId]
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
      groups: { ...state.groups, [targetGroupId]: nextGroup },
      tabs: nextTabs,
      focusedGroupId: targetGroupId,
      zoomedGroupId:
        state.zoomedGroupId && state.zoomedGroupId !== targetGroupId ? null : state.zoomedGroupId,
      mainMode: 'workbench',
    })
    if (replacedTabs.length > 0) {
      cleanupClosedEphemeralTabs(replacedTabs, state.workspaces, state.activeWorkspaceId, nextTabs)
    }
    return tab.id
  },

  setTabMode(tabId: string, kind: 'chat' | 'terminal'): void {
    const prev = state.tabs[tabId]
    if (!prev || (prev.kind !== 'chat' && prev.kind !== 'terminal')) return
    const isStructured = prev.runtime === 'structured'
    const isTerminalOnly = isTerminalOnlyProvider(prev.provider)
    const nextKind: 'chat' | 'terminal' = isStructured ? 'chat' : isTerminalOnly ? 'terminal' : kind
    if (!isStructured && !isTerminalOnly) {
      setSessionPref(sessionPrefKey(prev.node_ip, prev.name), { view: nextKind })
      setLastSessionView(nextKind)
    }
    if (prev.kind === nextKind) return
    const nextTab: PaneTab =
      nextKind === 'chat'
        ? {
            id: prev.id,
            kind: 'chat',
            node_ip: prev.node_ip,
            name: prev.name,
            writable: prev.writable,
            label: prev.label,
            node: prev.node,
            provider: prev.provider,
            runtime: prev.runtime,
            cwd: prev.cwd,
          }
        : {
            id: prev.id,
            kind: 'terminal',
            node_ip: prev.node_ip,
            name: prev.name,
            writable: prev.writable,
            label: prev.label,
            node: prev.node,
            provider: prev.provider,
            runtime: prev.runtime,
            cwd: prev.cwd,
          }
    commit({
      ...state,
      tabs: { ...state.tabs, [tabId]: nextTab },
    })
  },

  openSession(
    session: {
      node_ip: string
      name: string
      writable: boolean
      label?: string
      node?: string
      provider?: string
      runtime?: string
      cwd?: string
      kind?: 'chat' | 'terminal'
      defaultKind?: 'chat' | 'terminal'
    },
    opts?: { groupId?: string; split?: 'right' | 'down' },
  ): string {
    const prefKey = sessionPrefKey(session.node_ip, session.name)
    const isStructured = session.runtime === 'structured'
    const isTerminalOnly = isTerminalOnlyProvider(session.provider)

    // If explicitly targeting a split or a specific pane inside the CURRENT workspace
    if (opts?.split || opts?.groupId) {
      const kind: 'chat' | 'terminal' = isStructured
        ? 'chat'
        : isTerminalOnly
          ? 'terminal'
          : (session.kind ??
              getSessionPref(prefKey).view ??
              getLastSessionView() ??
              session.defaultKind ??
              'terminal')
      const spec: NewPaneTab =
        kind === 'chat'
          ? {
              kind: 'chat',
              node_ip: session.node_ip,
              name: session.name,
              writable: session.writable,
              label: session.label,
              node: session.node,
              provider: session.provider,
              runtime: session.runtime,
              cwd: session.cwd,
            }
          : {
              kind: 'terminal',
              node_ip: session.node_ip,
              name: session.name,
              writable: session.writable,
              label: session.label,
              node: session.node,
              provider: session.provider,
              runtime: session.runtime,
              cwd: session.cwd,
            }
      return this.openTab(spec, { groupId: opts.groupId, split: opts.split, dedupe: !opts.split })
    }

    // Workspace-level open (from Overview, CommandPalette, or NewSession):
    // 1) If this session already belongs to ANY workspace -> switch atomically to that workspace!
    const existing = findSessionAcrossWorkspaces(state, session.node_ip, session.name)
    if (existing) {
      this.activateWorkspace(existing.workspaceId)
      if (session.kind && existing.tab.kind !== session.kind) {
        this.setTabMode(existing.tabId, session.kind)
      }
      this.focusGroup(existing.groupId)
      return existing.tabId
    }

    // 2) Otherwise -> create a fresh Workspace for this session and switch to it!
    const kind: 'chat' | 'terminal' = isStructured
      ? 'chat'
      : isTerminalOnly
        ? 'terminal'
        : (session.kind ??
            getSessionPref(prefKey).view ??
            getLastSessionView() ??
            session.defaultKind ??
            'terminal')
    const spec: NewPaneTab =
      kind === 'chat'
        ? {
            kind: 'chat',
            node_ip: session.node_ip,
            name: session.name,
            writable: session.writable,
            label: session.label,
            node: session.node,
            provider: session.provider,
            runtime: session.runtime,
            cwd: session.cwd,
          }
        : {
            kind: 'terminal',
            node_ip: session.node_ip,
            name: session.name,
            writable: session.writable,
            label: session.label,
            node: session.node,
            provider: session.provider,
            runtime: session.runtime,
            cwd: session.cwd,
          }
    const wsId = this.createWorkspaceWithTab(spec, {
      node_ip: session.node_ip,
      cwd: session.cwd || '~',
    })
    const activeTab = state.workspaces[wsId]?.layout.tabs
    return activeTab ? Object.keys(activeTab)[0] || '' : ''
  },

  openBrowser(url: string, opts?: { groupId?: string; split?: 'right' | 'down' }): string {
    const normalized = url.trim() ? normUrl(url.trim()) : ''
    return this.openTab({ kind: 'browser', url: normalized }, opts)
  },

  openFiles(
    spec: { node_ip: string; root: string; path: string; nodeName?: string; selectedFile?: string },
    opts?: { groupId?: string; split?: 'right' | 'down' },
  ): string {
    return this.openTab(
      {
        kind: 'files',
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
    commit({
      ...state,
      tabs: { ...state.tabs, [tabId]: next },
    })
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
      const targetTabId = targetGroup.activeTabId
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
      })
      return
    }

    // Edge drop: split targetGroupId in direction of `zone` and collapse emptied fromGroup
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
      root: nextRoot,
      groups: nextGroups,
      focusedGroupId: newGroupId,
      zoomedGroupId: null,
    })
  },

  splitGroup(groupId: string, dir: SplitDir, initialTab?: NewPaneTab): string {
    const targetGroupId = resolveGroupId(state, groupId)
    const newGroupId = uid('g')
    const nextRoot = insertGroupSplit(state.root, targetGroupId, dir, 'after', newGroupId, uid('s'))
    if (!nextRoot) return targetGroupId

    const nextTabs = { ...state.tabs }
    let tabIds: string[] = []
    let activeTabId: string | null = null
    if (initialTab) {
      const tab = createTab(initialTab)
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
      focusedGroupId: newGroupId,
      zoomedGroupId: null,
      mainMode: 'workbench',
    })
    return newGroupId
  },

  closeGroup(groupId: string): void {
    const g = state.groups[groupId]
    if (!g) return
    const removed: PaneTab[] = []
    const nextTabs = { ...state.tabs }
    for (const tid of g.tabIds) {
      if (nextTabs[tid]) removed.push(nextTabs[tid])
      delete nextTabs[tid]
    }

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
        zoomedGroupId: null,
      })
      cleanupClosedEphemeralTabs(removed, state.workspaces, state.activeWorkspaceId, nextTabs)
      return
    }

    const nextRoot = removeGroupFromTree(state.root, groupId)
    if (!nextRoot) return
    const nextGroups = { ...state.groups }
    delete nextGroups[groupId]
    const remaining = listGroupIds(nextRoot)
    const nextFocused = state.focusedGroupId === groupId ? remaining[0] : state.focusedGroupId

    commit({
      ...state,
      root: nextRoot,
      groups: nextGroups,
      tabs: nextTabs,
      focusedGroupId: nextFocused,
      zoomedGroupId: normalizeZoom(nextRoot, state.zoomedGroupId === groupId ? null : state.zoomedGroupId),
    })
    cleanupClosedEphemeralTabs(removed, state.workspaces, state.activeWorkspaceId, nextTabs)
  },

  setSplitRatio(splitId: string, ratio: number): void {
    if (!Number.isFinite(ratio)) return
    const clamped = Math.max(0.08, Math.min(0.92, ratio))
    const nextRoot = updateSplitRatio(state.root, splitId, clamped)
    if (nextRoot === state.root) return
    commit({ ...state, root: nextRoot })
  },

  toggleZoom(groupId: string): void {
    const ids = listGroupIds(state.root)
    if (state.zoomedGroupId === groupId) {
      commit({ ...state, zoomedGroupId: null })
      return
    }
    if (ids.length <= 1 || !ids.includes(groupId)) return
    commit({ ...state, zoomedGroupId: groupId, focusedGroupId: groupId })
  },

  zoomedGroupId(): string | null {
    return normalizeZoom(state.root, state.zoomedGroupId)
  },

  protectSession(nodeIp: string, fullName: string, ttlMs = 20_000): void {
    protectedSessions.set(`${nodeIp}/${fullName}`, Date.now() + ttlMs)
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
    const byKey = new Map<string, Session>()
    for (const s of sessions) byKey.set(`${s.node_ip}/${s.name}`, s)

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
        if (tab.kind !== 'chat' && tab.kind !== 'terminal') continue
        const key = `${tab.node_ip}/${tab.name}`
        const live = byKey.get(key)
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
        coveredSessions.add(key)
        const liveCwd = normalizeProjectPath(live.live_cwd || live.cwd || tab.cwd || '~')
        const liveLabel = sessName(live, labels, prefix)
        const liveNode = nodeNameOf(live.node_ip, nodes, labels)
        if (
          tab.cwd !== liveCwd ||
          tab.label !== liveLabel ||
          tab.node !== liveNode ||
          tab.provider !== live.provider ||
          tab.runtime !== live.runtime
        ) {
          nextTabs[tab.id] = {
            ...tab,
            cwd: liveCwd,
            label: liveLabel,
            node: liveNode,
            provider: live.provider,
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

    // Drop stale dismissed keys for sessions that no longer exist
    const dismissedSet = new Set(state.dismissedSessions.filter((k) => byKey.has(k)))
    if (dismissedSet.size !== state.dismissedSessions.length) changed = true

    // 2. Auto-seed workspaces for live persistent sessions not yet covered & not dismissed
    const persistent = sessions.filter((s) => !s.ephemeral)
    for (const s of persistent) {
      const key = `${s.node_ip}/${s.name}`
      if (coveredSessions.has(key) || dismissedSet.has(key)) continue
      const prefKey = sessionPrefKey(s.node_ip, s.name)
      const isStructured = s.runtime === 'structured'
      const isTerminalOnly = isTerminalOnlyProvider(s.provider)
      const kind: 'chat' | 'terminal' = isStructured
        ? 'chat'
        : isTerminalOnly
          ? 'terminal'
          : (getSessionPref(prefKey).view ?? getLastSessionView() ?? s.default_view ?? 'terminal')
      const cwd = normalizeProjectPath(s.live_cwd || s.cwd || '~')
      const tab = createTab(
        kind === 'chat'
          ? {
              kind: 'chat',
              node_ip: s.node_ip,
              name: s.name,
              writable: s.writable,
              label: sessName(s, labels, prefix),
              node: nodeNameOf(s.node_ip, nodes, labels),
              provider: s.provider,
              runtime: s.runtime,
              cwd,
            }
          : {
              kind: 'terminal',
              node_ip: s.node_ip,
              name: s.name,
              writable: s.writable,
              label: sessName(s, labels, prefix),
              node: nodeNameOf(s.node_ip, nodes, labels),
              provider: s.provider,
              runtime: s.runtime,
              cwd,
            },
      )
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

    // Remove empty placeholder workspace if real workspaces exist now
    if (nextOrder.length > 1) {
      const prunedOrder = nextOrder.filter((wid) => {
        const ws = nextWorkspaces[wid]
        if (ws && Object.keys(ws.layout.tabs).length === 0 && !ws.title && !ws.pinned) {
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
        },
        activeId,
      ),
      { skipSyncActive: true },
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
      if (tab && (tab.kind === 'chat' || tab.kind === 'terminal')) {
        out.add(`${tab.node_ip}/${tab.name}`)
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

  setLeftWidth(w: number): void {
    if (!Number.isFinite(w)) return
    const next = clamp(w, MIN_LEFT_WIDTH, MAX_LEFT_WIDTH)
    if (state.leftWidth === next) return
    commit({ ...state, leftWidth: next }, { skipSyncActive: true })
  },
}

export function usePaneVersion(): number {
  return useSyncExternalStore(subscribe, () => version, () => version)
}

export function usePaneState(): PaneState {
  return useSyncExternalStore(subscribe, () => state, () => state)
}
