import { useSyncExternalStore } from 'react'
import { kPost } from '@/lib/api'
import { stripPrefix } from '@/lib/kore'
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
} from './types'

const STORAGE_KEY = 'kore.workbench.v1'

const DEFAULT_LEFT_WIDTH = 264
const MIN_LEFT_WIDTH = 220
const MAX_LEFT_WIDTH = 440

let seq = 2
let version = 0
let defaultSessionSeeded = false
const listeners = new Set<() => void>()
// Short-lived protection for freshly spawned sessions so an in-flight stale roster response
// doesn't immediately prune the tab before the next cluster scan includes it.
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

function createInitialState(): PaneState {
  const groupId = 'g1'
  return {
    root: { type: 'group', groupId },
    groups: { [groupId]: { id: groupId, tabIds: [], activeTabId: null } },
    tabs: {},
    focusedGroupId: groupId,
    zoomedGroupId: null,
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

function restoreState(): PaneState {
  const fallback = createInitialState()
  try {
    const rawStr = localStorage.getItem(STORAGE_KEY)
    if (!rawStr) return fallback
    const d = JSON.parse(rawStr) as Record<string, unknown>
    if (!d || typeof d !== 'object' || Array.isArray(d)) return fallback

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
    if (!root || seenGroups.size === 0) return fallback

    const tabs: Record<string, PaneTab> = {}
    const groups: Record<string, TabGroup> = {}
    const claimedTabs = new Set<string>()

    for (const gid of seenGroups) {
      const rg = rawGroups[gid] as Record<string, unknown> | undefined
      const rawTabIds = Array.isArray(rg?.tabIds) ? rg.tabIds : []
      const rawActiveId = typeof rg?.activeTabId === 'string' ? rg.activeTabId : null
      const tabIds: string[] = []
      const seenSessionInGroup = new Map<string, string>()
      for (const tid of rawTabIds) {
        if (typeof tid !== 'string' || claimedTabs.has(tid)) continue
        const clean = sanitizeTab(rawTabs[tid])
        if (!clean) continue
        // Migrate legacy duplicate chat+terminal tabs for the same session in one group into one unified tab
        if (clean.kind === 'chat' || clean.kind === 'terminal') {
          const sk = `${clean.node_ip}/${clean.name}`
          const prevId = seenSessionInGroup.get(sk)
          if (prevId) {
            if (tid === rawActiveId) {
              // Keep the active mode on the surviving single tab
              const idx = tabIds.indexOf(prevId)
              delete tabs[prevId]
              tabs[tid] = clean
              if (idx >= 0) tabIds[idx] = tid
              seenSessionInGroup.set(sk, tid)
              claimedTabs.add(tid)
            }
            continue
          }
          seenSessionInGroup.set(sk, tid)
        }
        claimedTabs.add(tid)
        tabs[tid] = clean
        tabIds.push(tid)
      }
      const activeTabId =
        rawActiveId && tabIds.includes(rawActiveId)
          ? rawActiveId
          : (tabIds[0] ?? null)
      groups[gid] = { id: gid, tabIds, activeTabId }
    }

    const groupList = listGroupIds(root)
    const focusedGroupId =
      typeof d.focusedGroupId === 'string' && groups[d.focusedGroupId]
        ? d.focusedGroupId
        : groupList[0]

    const mainMode: MainShellMode = d.mainMode === 'overview' ? 'overview' : 'workbench'

    let maxNum = 1
    const bump = (id: string) => {
      const m = /(\d+)$/.exec(id)
      if (m) {
        const n = parseInt(m[1], 10)
        if (n > maxNum) maxNum = n
      }
    }
    for (const gid of seenGroups) bump(gid)
    for (const tid of claimedTabs) bump(tid)
    for (const sid of splitIds) bump(sid)
    seq = maxNum + 1

    return {
      root,
      groups,
      tabs,
      focusedGroupId,
      zoomedGroupId: null,
      mainMode,
      leftOpen: typeof d.leftOpen === 'boolean' ? d.leftOpen : true,
      leftWidth:
        typeof d.leftWidth === 'number' && Number.isFinite(d.leftWidth)
          ? clamp(d.leftWidth, MIN_LEFT_WIDTH, MAX_LEFT_WIDTH)
          : DEFAULT_LEFT_WIDTH,
    }
  } catch {
    return fallback
  }
}

let state: PaneState = restoreState()

function save() {
  try {
    localStorage.setItem(STORAGE_KEY, JSON.stringify(state))
  } catch {
    /* ignore storage quota / private mode errors */
  }
}

function commit(next: PaneState) {
  state = next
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
    // One unified tab per session: Chat and Terminal switch in-place within the same tab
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

type DedupeScope = 'group' | 'all'

function findDedupeHit(
  s: PaneState,
  spec: NewPaneTab,
  targetGroupId: string,
  scope: DedupeScope,
): { groupId: string; tabId: string } | null {
  // Check target group first
  const tg = s.groups[targetGroupId]
  if (tg) {
    for (const tid of tg.tabIds) {
      const t = s.tabs[tid]
      if (t && matchesTab(t, spec)) return { groupId: targetGroupId, tabId: tid }
    }
  }
  // Explicit group-targeted operations NEVER reach into sibling split panes
  if (scope === 'group') return null

  // For browser and files, only dedupe inside the same group so users can open side-by-side copies
  if (spec.kind === 'browser' || spec.kind === 'files') return null

  // For untargeted global navigation (chat, terminal, overview): dedupe across all groups
  for (const gid of listGroupIds(s.root)) {
    if (gid === targetGroupId) continue
    const g = s.groups[gid]
    if (!g) continue
    for (const tid of g.tabIds) {
      const t = s.tabs[tid]
      if (t && matchesTab(t, spec)) return { groupId: gid, tabId: tid }
    }
  }
  return null
}

function hasSessionInOtherGroup(
  s: PaneState,
  node_ip: string,
  name: string,
  excludeGroupId: string,
): boolean {
  for (const gid of listGroupIds(s.root)) {
    if (gid === excludeGroupId) continue
    const g = s.groups[gid]
    if (!g) continue
    for (const tid of g.tabIds) {
      const t = s.tabs[tid]
      if (
        t &&
        (t.kind === 'chat' || t.kind === 'terminal') &&
        t.node_ip === node_ip &&
        t.name === name
      ) {
        return true
      }
    }
  }
  return false
}

function splitSpecToDirPlace(split: 'right' | 'down' | 'left' | 'up'): { dir: SplitDir; place: SplitPlace } {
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

function dropZoneToDirPlace(zone: Exclude<DropZone, 'center'>): { dir: SplitDir; place: SplitPlace } {
  switch (zone) {
    case 'left':
      return { dir: 'row', place: 'before' }
    case 'right':
      return { dir: 'row', place: 'after' }
    case 'top':
      return { dir: 'col', place: 'before' }
    case 'bottom':
      return { dir: 'col', place: 'after' }
  }
}

function createTab(spec: NewPaneTab): PaneTab {
  const id = uid('t')
  return { ...spec, id } as PaneTab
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

function cleanupClosedEphemeralTabs(removed: PaneTab[], remaining: Record<string, PaneTab>): void {
  const stillOpen = new Set<string>()
  for (const t of Object.values(remaining)) {
    if (t.kind === 'terminal' || t.kind === 'chat') {
      stillOpen.add(`${t.node_ip}/${t.name}`)
    }
  }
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

export const paneStore = {
  get(): PaneState {
    return state
  },

  subscribe,

  activeGroupId(): string {
    return resolveGroupId(state)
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

    // Pass 1: active session tab in a candidate group
    for (const gid of candidates) {
      const g = state.groups[gid]
      const active = g?.activeTabId ? state.tabs[g.activeTabId] : null
      if (active && (active.kind === 'chat' || active.kind === 'terminal')) {
        return active
      }
    }
    // Pass 2: any open session tab in a candidate group
    for (const gid of candidates) {
      const g = state.groups[gid]
      if (!g) continue
      for (let i = g.tabIds.length - 1; i >= 0; i--) {
        const t = state.tabs[g.tabIds[i]]
        if (t && (t.kind === 'chat' || t.kind === 'terminal')) {
          return t
        }
      }
    }
    return null
  },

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
    const scope: DedupeScope = opts?.groupId ? 'group' : 'all'

    if (!opts?.split && dedupe) {
      const hit = findDedupeHit(state, tabSpec, targetGroupId, scope)
      if (hit) {
        const g = state.groups[hit.groupId]
        // Merge updated metadata (like writable/label/node/provider/runtime) if session tab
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
          }
          const merged: PaneTab =
            tabSpec.kind === 'chat'
              ? {
                  ...base,
                  kind: 'chat',
                  pane: prevTab.kind === 'chat' ? prevTab.pane : undefined,
                }
              : {
                  ...base,
                  kind: 'terminal',
                  window: prevTab.kind === 'terminal' ? prevTab.window : undefined,
                  pane: prevTab.kind === 'terminal' ? prevTab.pane : undefined,
                }
          nextTabs = { ...state.tabs, [hit.tabId]: merged }
        }
        commit({
          ...state,
          tabs: nextTabs,
          groups: {
            ...state.groups,
            [hit.groupId]: { ...g, activeTabId: hit.tabId },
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

    if (opts?.split) {
      const { dir, place } = splitSpecToDirPlace(opts.split)
      const newGroupId = uid('g')
      const nextRoot = insertGroupSplit(state.root, targetGroupId, dir, place, newGroupId, uid('s'))
      if (nextRoot) {
        const newGroup: TabGroup = { id: newGroupId, tabIds: [tab.id], activeTabId: tab.id }
        commit({
          ...state,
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

    const targetGroup = state.groups[targetGroupId]
    const nextGroup: TabGroup = {
      ...targetGroup,
      tabIds: [...targetGroup.tabIds, tab.id],
      activeTabId: tab.id,
    }
    commit({
      ...state,
      groups: { ...state.groups, [targetGroupId]: nextGroup },
      tabs: { ...state.tabs, [tab.id]: tab },
      focusedGroupId: targetGroupId,
      zoomedGroupId:
        state.zoomedGroupId && state.zoomedGroupId !== targetGroupId ? null : state.zoomedGroupId,
      mainMode: 'workbench',
    })
    return tab.id
  },

  setTabMode(tabId: string, kind: 'chat' | 'terminal'): void {
    const prev = state.tabs[tabId]
    if (!prev || (prev.kind !== 'chat' && prev.kind !== 'terminal')) return
    const isStructured = prev.runtime === 'structured'
    const isShell = prev.provider === 'shell'
    const nextKind: 'chat' | 'terminal' = isStructured ? 'chat' : isShell ? 'terminal' : kind
    if (!isStructured && !isShell) {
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
      /** Explicit user-requested view (e.g. "Open in Chat/Terminal" menu action). Overrides saved prefs. */
      kind?: 'chat' | 'terminal'
      /** Server-provided default_view fallback used only when no existing tab or saved user preference exists. */
      defaultKind?: 'chat' | 'terminal'
    },
    opts?: { groupId?: string; split?: 'right' | 'down' },
  ): string {
    const prefKey = sessionPrefKey(session.node_ip, session.name)
    const isStructured = session.runtime === 'structured'
    const isShell = session.provider === 'shell'
    const targetGroupId = resolveGroupId(state, opts?.groupId)
    const scope: DedupeScope = opts?.groupId ? 'group' : 'all'

    // If not explicitly splitting, keep one unified tab per session within the target scope
    // (preserving its current mode when explicit kind is omitted).
    let existingKind: 'chat' | 'terminal' | undefined
    if (!opts?.split) {
      const hit = findDedupeHit(
        state,
        {
          kind: 'terminal',
          node_ip: session.node_ip,
          name: session.name,
          writable: session.writable,
        },
        targetGroupId,
        scope,
      )
      if (hit) {
        const prev = state.tabs[hit.tabId]
        if (prev && (prev.kind === 'chat' || prev.kind === 'terminal')) {
          existingKind = prev.kind
        }
      }
    }

    const kind: 'chat' | 'terminal' = isStructured
      ? 'chat'
      : isShell
        ? 'terminal'
        : (session.kind ??
            existingKind ??
            getSessionPref(prefKey).view ??
            getLastSessionView() ??
            session.defaultKind ??
            'terminal')

    // Persist session view preference only when user explicitly picked a mode (or already had one),
    // never when opening a side-by-side split sibling.
    if (!isStructured && !isShell && !opts?.split && session.kind) {
      const hasSiblingCopy = hasSessionInOtherGroup(
        state,
        session.node_ip,
        session.name,
        targetGroupId,
      )
      if (!hasSiblingCopy) {
        setSessionPref(prefKey, { view: kind })
        setLastSessionView(kind)
      }
    }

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
          }

    return this.openTab(spec, opts)
  },

  openBrowser(url: string, opts?: { groupId?: string; split?: 'right' | 'down' }): string {
    const trimmed = String(url || '').trim()
    const normalized = trimmed ? normUrl(trimmed) || trimmed : ''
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

    const removed = state.tabs[tabId] ? [state.tabs[tabId]] : []
    const idx = g.tabIds.indexOf(tabId)
    const nextTabIds = g.tabIds.filter((id) => id !== tabId)
    const nextTabs = { ...state.tabs }
    delete nextTabs[tabId]

    const groupIds = listGroupIds(state.root)
    if (nextTabIds.length === 0 && groupIds.length > 1) {
      const nextRoot = removeGroupFromTree(state.root, groupId)
      if (nextRoot) {
        const nextGroups = { ...state.groups }
        delete nextGroups[groupId]
        const remaining = listGroupIds(nextRoot)
        const nextFocused =
          state.focusedGroupId === groupId ? remaining[0] : state.focusedGroupId
        commit({
          ...state,
          root: nextRoot,
          groups: nextGroups,
          tabs: nextTabs,
          focusedGroupId: nextFocused,
          zoomedGroupId: normalizeZoom(nextRoot, state.zoomedGroupId === groupId ? null : state.zoomedGroupId),
        })
        cleanupClosedEphemeralTabs(removed, nextTabs)
        return
      }
    }

    const nextActive =
      g.activeTabId === tabId
        ? (nextTabIds[Math.min(idx, nextTabIds.length - 1)] ?? null)
        : g.activeTabId

    commit({
      ...state,
      groups: {
        ...state.groups,
        [groupId]: { ...g, tabIds: nextTabIds, activeTabId: nextActive },
      },
      tabs: nextTabs,
    })
    cleanupClosedEphemeralTabs(removed, nextTabs)
  },

  closeOtherTabs(groupId: string, keepTabId: string): void {
    const g = state.groups[groupId]
    if (!g || !g.tabIds.includes(keepTabId) || g.tabIds.length <= 1) return
    const removed: PaneTab[] = []
    const nextTabs = { ...state.tabs }
    for (const id of g.tabIds) {
      if (id !== keepTabId) {
        if (nextTabs[id]) removed.push(nextTabs[id])
        delete nextTabs[id]
      }
    }
    commit({
      ...state,
      groups: {
        ...state.groups,
        [groupId]: { ...g, tabIds: [keepTabId], activeTabId: keepTabId },
      },
      tabs: nextTabs,
      focusedGroupId: groupId,
    })
    cleanupClosedEphemeralTabs(removed, nextTabs)
  },

  reorderTab(groupId: string, tabId: string, toIndex: number): void {
    const g = state.groups[groupId]
    if (!g) return
    const fromIdx = g.tabIds.indexOf(tabId)
    if (fromIdx < 0) return
    const nextIds = g.tabIds.slice()
    nextIds.splice(fromIdx, 1)
    const clamped = Math.max(0, Math.min(toIndex, nextIds.length))
    if (clamped === fromIdx) return
    nextIds.splice(clamped, 0, tabId)
    commit({
      ...state,
      groups: {
        ...state.groups,
        [groupId]: { ...g, tabIds: nextIds },
      },
    })
  },

  moveTab(
    tabId: string,
    fromGroupId: string,
    targetGroupId: string,
    zone: DropZone,
    insertIndex?: number,
  ): void {
    const fromGroup = state.groups[fromGroupId]
    const targetGroup = state.groups[targetGroupId]
    if (!fromGroup || !targetGroup || !state.tabs[tabId] || !fromGroup.tabIds.includes(tabId)) return

    if (zone === 'center') {
      if (fromGroupId === targetGroupId) {
        const fromIdx = fromGroup.tabIds.indexOf(tabId)
        let nextIds = fromGroup.tabIds
        if (insertIndex !== undefined) {
          const without = fromGroup.tabIds.filter((id) => id !== tabId)
          const adjusted = insertIndex > fromIdx ? insertIndex - 1 : insertIndex
          const pos = Math.max(0, Math.min(adjusted, without.length))
          without.splice(pos, 0, tabId)
          nextIds = without
        }
        commit({
          ...state,
          groups: {
            ...state.groups,
            [targetGroupId]: { ...targetGroup, tabIds: nextIds, activeTabId: tabId },
          },
          focusedGroupId: targetGroupId,
        })
        return
      }

      const oldIdx = fromGroup.tabIds.indexOf(tabId)
      const nextFromIds = fromGroup.tabIds.filter((id) => id !== tabId)
      const nextTargetIds = targetGroup.tabIds.filter((id) => id !== tabId)
      const pos =
        insertIndex !== undefined
          ? Math.max(0, Math.min(insertIndex, nextTargetIds.length))
          : nextTargetIds.length
      nextTargetIds.splice(pos, 0, tabId)

      let nextRoot = state.root
      const nextGroups: Record<string, TabGroup> = {
        ...state.groups,
        [targetGroupId]: { ...targetGroup, tabIds: nextTargetIds, activeTabId: tabId },
      }

      const totalGroups = listGroupIds(state.root).length
      if (nextFromIds.length === 0 && totalGroups > 1) {
        const collapsed = removeGroupFromTree(nextRoot, fromGroupId)
        if (collapsed) {
          nextRoot = collapsed
          delete nextGroups[fromGroupId]
        } else {
          nextGroups[fromGroupId] = { ...fromGroup, tabIds: [], activeTabId: null }
        }
      } else {
        const nextFromActive =
          fromGroup.activeTabId === tabId
            ? (nextFromIds[Math.min(oldIdx, nextFromIds.length - 1)] ?? null)
            : fromGroup.activeTabId
        nextGroups[fromGroupId] = { ...fromGroup, tabIds: nextFromIds, activeTabId: nextFromActive }
      }

      commit({
        ...state,
        root: nextRoot,
        groups: nextGroups,
        focusedGroupId: targetGroupId,
        zoomedGroupId: normalizeZoom(
          nextRoot,
          state.zoomedGroupId && state.zoomedGroupId !== targetGroupId ? null : state.zoomedGroupId,
        ),
      })
      return
    }

    // Edge drop: split targetGroupId in direction of `zone`
    if (fromGroupId === targetGroupId && fromGroup.tabIds.length <= 1) {
      return
    }

    const oldIdx = fromGroup.tabIds.indexOf(tabId)
    const nextFromIds = fromGroup.tabIds.filter((id) => id !== tabId)
    const newGroupId = uid('g')
    const { dir, place } = dropZoneToDirPlace(zone)

    let nextRoot = insertGroupSplit(state.root, targetGroupId, dir, place, newGroupId, uid('s'))
    if (!nextRoot) return

    const nextGroups: Record<string, TabGroup> = {
      ...state.groups,
      [newGroupId]: { id: newGroupId, tabIds: [tabId], activeTabId: tabId },
    }

    if (fromGroupId !== targetGroupId && nextFromIds.length === 0) {
      const collapsed = removeGroupFromTree(nextRoot, fromGroupId)
      if (collapsed) {
        nextRoot = collapsed
        delete nextGroups[fromGroupId]
      } else {
        nextGroups[fromGroupId] = { ...fromGroup, tabIds: [], activeTabId: null }
      }
    } else {
      const nextFromActive =
        fromGroup.activeTabId === tabId
          ? (nextFromIds[Math.min(oldIdx, nextFromIds.length - 1)] ?? null)
          : fromGroup.activeTabId
      nextGroups[fromGroupId] = { ...fromGroup, tabIds: nextFromIds, activeTabId: nextFromActive }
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
      commit({
        ...state,
        groups: {
          ...state.groups,
          [groupId]: { id: groupId, tabIds: [], activeTabId: null },
        },
        tabs: nextTabs,
        zoomedGroupId: null,
      })
      cleanupClosedEphemeralTabs(removed, nextTabs)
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
    cleanupClosedEphemeralTabs(removed, nextTabs)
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

  pruneSessions(aliveKeys: Set<string>, reachableIps: Set<string>): void {
    const now = Date.now()
    for (const [k, exp] of protectedSessions) {
      if (aliveKeys.has(k) || exp <= now) protectedSessions.delete(k)
    }
    const deadTabIds = new Set<string>()
    for (const tab of Object.values(state.tabs)) {
      if (tab.kind !== 'chat' && tab.kind !== 'terminal') continue
      const key = `${tab.node_ip}/${tab.name}`
      if (protectedSessions.has(key)) continue
      if (reachableIps.has(tab.node_ip) && !aliveKeys.has(key)) {
        deadTabIds.add(tab.id)
      }
    }
    if (deadTabIds.size === 0) return

    const nextTabs = { ...state.tabs }
    for (const id of deadTabIds) delete nextTabs[id]

    let nextRoot = state.root
    const nextGroups: Record<string, TabGroup> = {}
    const emptied: string[] = []

    for (const gid of listGroupIds(state.root)) {
      const g = state.groups[gid]
      if (!g) continue
      const nextIds = g.tabIds.filter((id) => !deadTabIds.has(id))
      const hadTabs = g.tabIds.length > 0
      const nextActive =
        g.activeTabId && nextIds.includes(g.activeTabId) ? g.activeTabId : (nextIds[0] ?? null)
      nextGroups[gid] = { ...g, tabIds: nextIds, activeTabId: nextActive }
      if (hadTabs && nextIds.length === 0) emptied.push(gid)
    }

    for (const gid of emptied) {
      const remainingIds = listGroupIds(nextRoot)
      if (remainingIds.length <= 1) break
      const collapsed = removeGroupFromTree(nextRoot, gid)
      if (collapsed) {
        nextRoot = collapsed
        delete nextGroups[gid]
      }
    }

    const validIds = collectGroupIds(nextRoot)
    const nextFocused = validIds.has(state.focusedGroupId)
      ? state.focusedGroupId
      : listGroupIds(nextRoot)[0]

    commit({
      ...state,
      root: nextRoot,
      groups: nextGroups,
      tabs: nextTabs,
      focusedGroupId: nextFocused,
      zoomedGroupId: normalizeZoom(nextRoot, state.zoomedGroupId),
    })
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

  ensureDefaultSession(session: Session, label: string, node: string): void {
    if (defaultSessionSeeded) return
    const totalTabs = Object.keys(state.tabs).length
    defaultSessionSeeded = true
    if (totalTabs > 0) return

    this.openSession({
      node_ip: session.node_ip,
      name: session.name,
      writable: session.writable,
      label,
      node,
      provider: session.provider,
      runtime: session.runtime,
      defaultKind: session.default_view,
    })
  },

  setMainMode(mode: MainShellMode): void {
    if (state.mainMode === mode) return
    commit({ ...state, mainMode: mode })
  },

  setLeftOpen(open: boolean): void {
    if (state.leftOpen === open) return
    commit({ ...state, leftOpen: open })
  },

  toggleLeft(): void {
    commit({ ...state, leftOpen: !state.leftOpen })
  },

  setLeftWidth(w: number): void {
    if (!Number.isFinite(w)) return
    const next = clamp(w, MIN_LEFT_WIDTH, MAX_LEFT_WIDTH)
    if (state.leftWidth === next) return
    commit({ ...state, leftWidth: next })
  },
}

export function usePaneVersion(): number {
  return useSyncExternalStore(subscribe, () => version, () => version)
}

export function usePaneState(): PaneState {
  return useSyncExternalStore(subscribe, () => state, () => state)
}
