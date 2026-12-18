import { useSyncExternalStore } from 'react'
import { apiGet, apiPost, createBlock, setActiveConnection } from './api'
import { idb } from './idb'
import type {
  ActivityRecord, AppPrefs, NodeMetrics, PaneTab, RosterData, SavedProject,
  ServerLayoutTree, ServerProfile, SessionBlock, SyncedAppState, Workspace, WsConnState,
} from './types'
import {
  DEFAULT_PREFS, applyThemeToDom, basenamePath, clamp, normalizeBaseUrl,
  normalizePath, projectKey, projectServerLayoutTree, uid,
} from './utils'
import {
  NavStack, balanceActiveWorkspace, closePaneInWorkspaces, consumeUrlAuthParams,
  deriveProfileName, insertPaneIntoWorkspaces, mergeRecentDir, mutateActiveWorkspace,
  reconcileWorkspacesWithRoster, resolveNodeLabel, resolveSessionTitle,
  syncDocumentTitleAndBadge, updateRatioInActive,
} from './workspace'
import { koreWs } from './ws'

export interface AppStoreSnapshot {
  ready: boolean; authenticated: boolean; authError: string | null
  profiles: ServerProfile[]; activeProfileId: string | null
  wsState: WsConnState; rttMs: number | null
  roster: RosterData | null; sysinfo: Record<string, NodeMetrics>; activities: ActivityRecord[]
  workspaces: Workspace[]; activeWorkspaceId: string | null; mainView: 'workspace' | 'overview'
  savedProjects: SavedProject[]; prefs: AppPrefs
  seenSeqs: Record<string, number>; recentDirs: Record<string, string[]>
  sidebarWidth: number; sidebarCollapsed: boolean
  mobileTab: 'projects' | 'stage' | 'overview'
  nodeFilter: string | null; searchQuery: string
  cloudSyncRev: number; canGoBack: boolean; canGoForward: boolean
}

const KV_APP_STATE = 'app_state'
const KV_ACTIVE_PROFILE = 'active_profile_id'
const KV_UI_LAYOUT = 'ui_layout'
const CLOUD_SYNC_DEBOUNCE_MS = 600
const SYSINFO_POLL_MS = 15_000

const listeners = new Set<() => void>()
const nav = new NavStack()
let bootstrapped = false
let syncTimer: ReturnType<typeof setTimeout> | null = null
let sysinfoTimer: ReturnType<typeof setInterval> | null = null

let state: AppStoreSnapshot = {
  ready: false, authenticated: false, authError: null, profiles: [], activeProfileId: null,
  wsState: 'idle', rttMs: null, roster: null, sysinfo: {}, activities: [],
  workspaces: [], activeWorkspaceId: null, mainView: 'workspace', savedProjects: [],
  prefs: { ...DEFAULT_PREFS }, seenSeqs: {}, recentDirs: {},
  sidebarWidth: 268, sidebarCollapsed: false, mobileTab: 'stage',
  nodeFilter: null, searchQuery: '', cloudSyncRev: 0, canGoBack: false, canGoForward: false,
}

function patch(p: Partial<AppStoreSnapshot>): void {
  state = { ...state, ...p }
  for (const fn of listeners) { try { fn() } catch { /* ignore */ } }
}

function syncedSnapshot(): SyncedAppState {
  return {
    version: 2, workspaces: state.workspaces, activeWorkspaceId: state.activeWorkspaceId,
    savedProjects: state.savedProjects, prefs: state.prefs, seenSeqs: state.seenSeqs, recentDirs: state.recentDirs,
  }
}

function refreshTitleBadge(): void {
  syncDocumentTitleAndBadge({
    roster: state.roster, activities: state.activities, workspaces: state.workspaces,
    activeWorkspaceId: state.activeWorkspaceId, mainView: state.mainView, soundEnabled: state.prefs.soundEnabled,
  })
}

function scheduleSync(): void {
  idb.setKV(KV_APP_STATE, syncedSnapshot()).catch(() => undefined)
  if (!state.authenticated) return
  if (syncTimer !== null) clearTimeout(syncTimer)
  syncTimer = setTimeout(() => {
    syncTimer = null
    if (!state.authenticated) return
    apiPost<{ ok: boolean; revision?: number }>('/api/v2/layout', { profile: 'app_state', payload: syncedSnapshot() })
      .then((res) => { if (typeof res.revision === 'number' && res.revision > state.cloudSyncRev) patch({ cloudSyncRev: res.revision }) })
      .catch(() => undefined)
  }, CLOUD_SYNC_DEBOUNCE_MS)
}

function pushNav(mainView: 'workspace' | 'overview', wsId: string | null, paneId: string | null): void {
  nav.push(mainView, wsId, paneId)
  state = { ...state, canGoBack: nav.canBack(), canGoForward: nav.canForward() }
}

function stepNav(delta: -1 | 1): void {
  const entry = nav.step(delta)
  if (!entry) return
  const workspaces = entry.workspaceId && entry.paneId
    ? state.workspaces.map((w) => (w.id === entry.workspaceId && entry.paneId! in w.panes ? { ...w, focusedPaneId: entry.paneId! } : w))
    : state.workspaces
  patch({
    workspaces, mainView: entry.mainView, activeWorkspaceId: entry.workspaceId ?? state.activeWorkspaceId,
    canGoBack: nav.canBack(), canGoForward: nav.canForward(),
  })
  refreshTitleBadge()
}

function defaultNodeIp(): string {
  return state.prefs.defaultNodeIp || state.roster?.nodes.find((n) => n.self)?.node_ip || state.roster?.nodes[0]?.node_ip || ''
}

function mergeRemoteState(remote: Partial<SyncedAppState>, revision?: number): void {
  const prefs: AppPrefs = { ...DEFAULT_PREFS, ...(remote.prefs ?? {}) }
  applyThemeToDom(prefs.theme)
  const workspaces = Array.isArray(remote.workspaces) ? remote.workspaces : state.workspaces
  const activeWorkspaceId =
    remote.activeWorkspaceId && workspaces.some((w) => w.id === remote.activeWorkspaceId)
      ? remote.activeWorkspaceId : workspaces[0]?.id ?? state.activeWorkspaceId
  patch({
    workspaces, activeWorkspaceId, prefs,
    savedProjects: Array.isArray(remote.savedProjects) ? remote.savedProjects : state.savedProjects,
    seenSeqs: { ...state.seenSeqs, ...(remote.seenSeqs ?? {}) },
    recentDirs: remote.recentDirs ? { ...state.recentDirs, ...remote.recentDirs } : state.recentDirs,
    cloudSyncRev: typeof revision === 'number' ? Math.max(state.cloudSyncRev, revision) : state.cloudSyncRev,
  })
  idb.setKV(KV_APP_STATE, syncedSnapshot()).catch(() => undefined)
  refreshTitleBadge()
}

function applyRoster(roster: RosterData): void {
  const { workspaces, activeWorkspaceId } = reconcileWorkspacesWithRoster(state.workspaces, state.activeWorkspaceId, roster)
  patch({ roster, workspaces, activeWorkspaceId })
  refreshTitleBadge()
}

function openPane(tab: PaneTab, meta: { node_ip: string; cwd: string; title?: string }, opts?: { split?: 'right' | 'down'; asNewWorkspace?: boolean }): void {
  const res = insertPaneIntoWorkspaces(state.workspaces, state.activeWorkspaceId, tab, { ...meta, node_ip: meta.node_ip || defaultNodeIp() }, opts)
  pushNav('workspace', res.activeWorkspaceId, res.focusedPaneId)
  patch({ workspaces: res.workspaces, activeWorkspaceId: res.activeWorkspaceId, mainView: 'workspace', mobileTab: 'stage' })
  scheduleSync()
  refreshTitleBadge()
}

function attachWsHandlers(): void {
  koreWs.onStatus((wsState, rttMs) => patch({ wsState, rttMs }))
  koreWs.onControl((msg) => {
    const t = typeof msg.t === 'string' ? msg.t : ''
    if (t === 'roster' && msg.data && typeof msg.data === 'object') applyRoster(msg.data as RosterData)
    else if (t === 'activity' && Array.isArray(msg.records)) { patch({ activities: msg.records as ActivityRecord[] }); refreshTitleBadge() }
    else if (t === 'layout_sync' && msg.profile === 'app_state') {
      const rev = typeof msg.revision === 'number' ? msg.revision : 0
      if (rev > state.cloudSyncRev && msg.payload && typeof msg.payload === 'object') mergeRemoteState(msg.payload as Partial<SyncedAppState>, rev)
    } else if (t === 'layout_tree' && msg.tree && typeof msg.tree === 'object') appStore.applyServerLayoutTree(msg.tree as ServerLayoutTree)
    else if (t === 'ui_prompt' && typeof window !== 'undefined') window.dispatchEvent(new CustomEvent('kore:ui-prompt', { detail: msg }))
  })
}

async function pullInitialData(): Promise<void> {
  const [rosterRes, sysRes, layoutRes, actRes, treeRes] = await Promise.allSettled([
    apiGet<RosterData>('/api/v2/roster'),
    apiGet<{ ok: boolean; nodes?: Record<string, NodeMetrics> }>('/api/v2/sysinfo'),
    apiGet<{ ok: boolean; revision?: number; payload?: Partial<SyncedAppState> | null }>('/api/v2/layout?profile=app_state'),
    apiGet<{ ok: boolean; records?: ActivityRecord[] }>('/api/v2/activity'),
    apiGet<{ ok: boolean; tree?: ServerLayoutTree }>('/api/v2/layout/tree'),
  ])
  if (layoutRes.status === 'fulfilled' && layoutRes.value.payload) {
    const rev = layoutRes.value.revision ?? 0
    if (rev >= state.cloudSyncRev) mergeRemoteState(layoutRes.value.payload, rev)
  }
  if (rosterRes.status === 'fulfilled' && rosterRes.value) applyRoster(rosterRes.value)
  if (sysRes.status === 'fulfilled' && sysRes.value.nodes) patch({ sysinfo: sysRes.value.nodes })
  if (actRes.status === 'fulfilled' && Array.isArray(actRes.value.records)) patch({ activities: actRes.value.records })
  if (treeRes.status === 'fulfilled' && treeRes.value.tree?.root && state.workspaces.length === 0) appStore.applyServerLayoutTree(treeRes.value.tree)
  refreshTitleBadge()
}

export const appStore = {
  subscribe(listener: () => void): () => void {
    listeners.add(listener)
    return () => listeners.delete(listener)
  },
  getSnapshot(): AppStoreSnapshot { return state },

  async bootstrap(): Promise<void> {
    if (bootstrapped) return
    bootstrapped = true
    attachWsHandlers()
    const [savedApp, uiLayout, profiles, savedActiveId] = await Promise.all([
      idb.getKV<SyncedAppState>(KV_APP_STATE),
      idb.getKV<{ sidebarWidth?: number; sidebarCollapsed?: boolean }>(KV_UI_LAYOUT),
      idb.getProfiles(),
      idb.getKV<string>(KV_ACTIVE_PROFILE),
    ])
    const prefs: AppPrefs = { ...DEFAULT_PREFS, ...(savedApp?.prefs ?? {}) }
    applyThemeToDom(prefs.theme)
    patch({
      profiles, prefs,
      workspaces: savedApp?.workspaces ?? [],
      activeWorkspaceId: savedApp?.activeWorkspaceId ?? savedApp?.workspaces?.[0]?.id ?? null,
      savedProjects: savedApp?.savedProjects ?? [],
      seenSeqs: savedApp?.seenSeqs ?? {},
      recentDirs: savedApp?.recentDirs ?? {},
      sidebarWidth: clamp(uiLayout?.sidebarWidth ?? 268, 200, 460),
      sidebarCollapsed: Boolean(uiLayout?.sidebarCollapsed),
    })

    const { token: urlToken, server: urlServer } = consumeUrlAuthParams()
    if (urlToken) {
      const ok = await appStore.connectProfile(normalizeBaseUrl(urlServer), urlToken)
      patch({ ready: true, authenticated: ok })
      return
    }
    const activeProf = profiles.find((p) => p.id === savedActiveId) ?? profiles[0] ?? null
    if (activeProf) {
      const ok = await appStore.connectProfile(activeProf.baseUrl, activeProf.token, activeProf.name)
      patch({ ready: true, authenticated: ok })
      return
    }
    const sameOrigin = normalizeBaseUrl('')
    setActiveConnection(sameOrigin, '')
    try {
      const r = await apiGet<RosterData>('/api/v2/roster')
      if (r && r.ok !== false) { await appStore.connectProfile(sameOrigin, '', 'Local'); patch({ ready: true }); return }
    } catch { /* auth required */ }
    patch({ ready: true, authenticated: false })
  },

  async connectProfile(baseUrl: string, token: string, name?: string): Promise<boolean> {
    const cleanBase = normalizeBaseUrl(baseUrl)
    const cleanToken = (token || '').trim()
    setActiveConnection(cleanBase, cleanToken)
    patch({ authError: null })
    try { await apiGet<RosterData>('/api/v2/roster') } catch (err) {
      patch({ authenticated: false, authError: err instanceof Error ? err.message : 'Connection failed' })
      return false
    }
    const existing = state.profiles.find((p) => normalizeBaseUrl(p.baseUrl) === cleanBase)
    const profile: ServerProfile = {
      id: existing?.id ?? uid('srv'), name: deriveProfileName(cleanBase, name || existing?.name),
      baseUrl: cleanBase, token: cleanToken, lastUsedAt: Date.now(),
    }
    await idb.saveProfile(profile)
    await idb.setKV(KV_ACTIVE_PROFILE, profile.id)
    patch({ authenticated: true, authError: null, profiles: await idb.getProfiles(), activeProfileId: profile.id })
    koreWs.configure(cleanBase, cleanToken)
    if (sysinfoTimer !== null) clearInterval(sysinfoTimer)
    sysinfoTimer = setInterval(() => {
      if (state.authenticated && (typeof document === 'undefined' || document.visibilityState !== 'hidden')) {
        appStore.refreshSysinfo().catch(() => undefined)
      }
    }, SYSINFO_POLL_MS)
    await pullInitialData()
    return true
  },

  async switchProfile(id: string): Promise<boolean> {
    const target = state.profiles.find((p) => p.id === id)
    if (!target) return false
    koreWs.disconnect()
    patch({ roster: null, sysinfo: {}, activities: [], cloudSyncRev: 0 })
    return appStore.connectProfile(target.baseUrl, target.token, target.name)
  },

  async removeProfile(id: string): Promise<void> {
    await idb.deleteProfile(id)
    const profiles = await idb.getProfiles()
    if (state.activeProfileId === id) {
      koreWs.disconnect()
      patch({ profiles, activeProfileId: null, authenticated: false, roster: null })
    } else patch({ profiles })
  },

  async refreshRoster(): Promise<void> {
    const roster = await apiGet<RosterData>('/api/v2/roster')
    if (roster) applyRoster(roster)
  },

  async refreshSysinfo(): Promise<void> {
    const res = await apiGet<{ ok: boolean; nodes?: Record<string, NodeMetrics> }>('/api/v2/sysinfo')
    if (res?.nodes) patch({ sysinfo: res.nodes })
  },

  openSession(sess: SessionBlock, opts?: { split?: 'right' | 'down'; asNewWorkspace?: boolean }): void {
    const cwd = sess.live_cwd || sess.cwd || ''
    openPane(
      {
        id: `pane-${sess.entity_id || uid('term')}`, kind: 'terminal', node_ip: sess.node_ip, name: sess.name,
        entity_id: sess.entity_id, cwd, provider: sess.detected_provider || sess.provider, ephemeral: sess.ephemeral,
      },
      { node_ip: sess.node_ip, cwd, title: appStore.sessionTitle(sess) }, opts,
    )
  },

  async launchTerminal(opts?: {
    node_ip?: string; cwd?: string; name?: string; provider?: string; command?: string[]
    split?: 'right' | 'down'; asNewWorkspace?: boolean
  }): Promise<boolean> {
    const nodeIp = opts?.node_ip || defaultNodeIp()
    const cwd = opts?.cwd || state.prefs.defaultCwd || ''
    const res = await createBlock({ node_ip: nodeIp || undefined, cwd: cwd || undefined, name: opts?.name, provider: opts?.provider, command: opts?.command })
    if (!res.ok) return false
    const resolvedCwd = res.cwd || cwd
    if (resolvedCwd) patch({ recentDirs: mergeRecentDir(state.recentDirs, res.node_ip || nodeIp || 'local', resolvedCwd) })
    openPane(
      {
        id: `pane-${res.entity_id || uid('term')}`, kind: 'terminal', node_ip: res.node_ip || nodeIp,
        name: res.name, entity_id: res.entity_id, cwd: resolvedCwd, provider: opts?.provider, ephemeral: res.ephemeral,
      },
      { node_ip: res.node_ip || nodeIp, cwd: resolvedCwd },
      { split: opts?.split, asNewWorkspace: opts?.asNewWorkspace },
    )
    appStore.refreshRoster().catch(() => undefined)
    return true
  },

  openFiles(node_ip: string, path: string, opts?: { split?: 'right' | 'down' }): void {
    const clean = normalizePath(path || '/')
    const ip = node_ip || defaultNodeIp()
    openPane({ id: uid('files'), kind: 'files', node_ip: ip, root: clean, path: clean }, { node_ip: ip, cwd: clean, title: basenamePath(clean) }, opts)
  },

  openBrowser(url: string, opts?: { node_ip?: string; split?: 'right' | 'down' }): void {
    const ip = opts?.node_ip || defaultNodeIp()
    openPane({ id: uid('web'), kind: 'browser', node_ip: ip, url }, { node_ip: ip, cwd: '', title: url }, opts)
  },

  setMainView(v: 'workspace' | 'overview'): void {
    pushNav(v, state.activeWorkspaceId, null)
    patch({ mainView: v, mobileTab: v === 'overview' ? 'overview' : 'stage' })
    refreshTitleBadge()
  },

  activateWorkspace(id: string): void {
    const ws = state.workspaces.find((w) => w.id === id)
    if (!ws) return
    pushNav('workspace', ws.id, ws.focusedPaneId)
    patch({ activeWorkspaceId: ws.id, mainView: 'workspace', mobileTab: 'stage' })
    scheduleSync(); refreshTitleBadge()
  },

  closePane(paneId: string): void {
    const res = closePaneInWorkspaces(state.workspaces, state.activeWorkspaceId, paneId)
    if (!res) return
    patch(res); scheduleSync(); refreshTitleBadge()
  },

  focusPane(paneId: string): void {
    const ws = state.workspaces.find((w) => paneId in w.panes)
    if (!ws || (ws.focusedPaneId === paneId && state.activeWorkspaceId === ws.id && state.mainView === 'workspace')) return
    pushNav('workspace', ws.id, paneId)
    patch({
      workspaces: state.workspaces.map((w) => (w.id === ws.id ? { ...w, focusedPaneId: paneId, updatedAt: Date.now() } : w)),
      activeWorkspaceId: ws.id, mainView: 'workspace',
    })
    scheduleSync(); refreshTitleBadge()
  },

  toggleZoomPane(paneId?: string): void {
    const next = mutateActiveWorkspace(state.workspaces, state.activeWorkspaceId, (ws) => {
      const target = paneId || ws.focusedPaneId
      if (!target || !(target in ws.panes)) return null
      return { ...ws, zoomedPaneId: ws.zoomedPaneId === target ? null : target, focusedPaneId: target, updatedAt: Date.now() }
    })
    if (next) { patch({ workspaces: next }); scheduleSync() }
  },

  setSplitRatio(splitId: string, ratio: number): void {
    const next = updateRatioInActive(state.workspaces, state.activeWorkspaceId, splitId, ratio)
    if (next) { patch({ workspaces: next }); scheduleSync() }
  },

  balanceSplits(): void {
    const next = balanceActiveWorkspace(state.workspaces, state.activeWorkspaceId)
    if (next) { patch({ workspaces: next }); scheduleSync() }
  },

  applyServerLayoutTree(tree: ServerLayoutTree): void {
    const projected = projectServerLayoutTree(tree, state.workspaces, state.activeWorkspaceId, state.roster?.sessions ?? [], defaultNodeIp())
    if (!projected) return
    const exists = state.workspaces.some((w) => w.id === projected.id)
    const workspaces = exists ? state.workspaces.map((w) => (w.id === projected.id ? projected : w)) : [...state.workspaces, projected]
    pushNav('workspace', projected.id, projected.focusedPaneId)
    patch({ workspaces, activeWorkspaceId: projected.id })
    idb.setKV(KV_APP_STATE, syncedSnapshot()).catch(() => undefined)
    refreshTitleBadge()
  },

  navigateBack(): void { stepNav(-1) },
  navigateForward(): void { stepNav(1) },

  setPrefs(p: Partial<AppPrefs>): void {
    const prefs: AppPrefs = { ...state.prefs, ...p }
    if (p.theme) applyThemeToDom(prefs.theme)
    patch({ prefs }); scheduleSync()
  },

  togglePinProject(node_ip: string, cwd: string): void {
    const key = projectKey(node_ip, cwd)
    const exists = state.savedProjects.some((p) => p.key === key)
    const savedProjects = exists
      ? state.savedProjects.map((p) => (p.key === key ? { ...p, pinned: !p.pinned } : p))
      : [...state.savedProjects, { key, node_ip, cwd: normalizePath(cwd), pinned: true }]
    patch({ savedProjects }); scheduleSync()
  },

  setSidebarWidth(w: number): void {
    const sidebarWidth = clamp(Math.round(w), 200, 460)
    patch({ sidebarWidth })
    idb.setKV(KV_UI_LAYOUT, { sidebarWidth, sidebarCollapsed: state.sidebarCollapsed }).catch(() => undefined)
  },

  toggleSidebar(): void {
    const sidebarCollapsed = !state.sidebarCollapsed
    patch({ sidebarCollapsed })
    idb.setKV(KV_UI_LAYOUT, { sidebarWidth: state.sidebarWidth, sidebarCollapsed }).catch(() => undefined)
  },

  setMobileTab(t: 'projects' | 'stage' | 'overview'): void { patch({ mobileTab: t, mainView: t === 'overview' ? 'overview' : 'workspace' }) },
  setNodeFilter(ip: string | null): void { patch({ nodeFilter: ip }) },
  setSearchQuery(q: string): void { patch({ searchQuery: q }) },
  markSeen(sk: string): void { patch({ seenSeqs: { ...state.seenSeqs, [sk]: Date.now() } }); scheduleSync() },
  sessionTitle(s: SessionBlock): string { return resolveSessionTitle(state.roster, s) },
  nodeLabel(ip: string): string { return resolveNodeLabel(state.roster, ip) },

  async resetLocalCache(): Promise<void> {
    await idb.clearAll()
    koreWs.disconnect()
    patch({
      authenticated: false, profiles: [], activeProfileId: null, workspaces: [],
      activeWorkspaceId: null, savedProjects: [], seenSeqs: {}, recentDirs: {}, cloudSyncRev: 0,
    })
  },
}

export function useAppStore(): AppStoreSnapshot {
  return useSyncExternalStore(appStore.subscribe, appStore.getSnapshot, appStore.getSnapshot)
}
