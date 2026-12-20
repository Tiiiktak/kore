import { useSyncExternalStore } from 'react'
import { resolveFriendlyHostLabel } from './acp'
import { apiGet, createBlock, setActiveConnection } from './api'
import { idb } from './idb'
import { applyLanguageToDom } from './i18n'
import {
  addLocalFloatingPolymorphicBlock,
  applySessionView,
  applyTermMetadataEvent,
  balanceLayoutRatios,
  closeLocalBlockInModel,
  collectBalancedSplitUpdates,
  createEmptyObjectModel,
  findBlockLocation,
  findSplitAdjacentBlocks,
  getActiveSessionView,
  getActiveWindowView,
  getFloatingLayers,
  getTiledLayer,
  insertLocalPolymorphicWindow,
  isLocalVirtualId,
  markBlockRead,
  normalizeBlockHost,
  recordFocusPlace,
  splitWithLocalPolymorphicBlock,
  updateBlockConfigInModel,
  updateSplitRatioInLayout,
  type ObjectModelState,
} from './objectModel'
import { claimPairingCode, parsePairingUri, type PairingParseResult } from './pairing'
import {
  isTerminalFlavor,
  type FocusDirection,
  type LayerState,
  type PanelConfig,
  type PanelFlavorInput,
  type Rect,
  type SplitDirection,
} from './protocol'
import { koreRpc, panelLayoutSpec } from './rpc'
import type {
  ActivityRecord,
  AppPrefs,
  NodeMetrics,
  PaneTab,
  RosterData,
  SavedProject,
  ServerProfile,
  SessionBlock,
  SyncedAppState,
  Workspace,
  WsConnState,
} from './types'
import {
  DEFAULT_PREFS,
  applyDensityToDom,
  applyThemeToDom,
  basenamePath,
  clamp,
  normalizeBaseUrl,
  normalizePath,
  persistTerminalLocalPrefs,
  projectKey,
  readStoredPrefsFallback,
  uid,
} from './utils'
import {
  defaultFloatingBounds,
  handleIncomingControlEvent,
  runV21Bootstrap,
  scheduleSessionViewFetch,
  v21SetLayerState,
  v21SplitBlock,
  v21UnfloatBlock,
  type SyncCallbacks,
} from './v21Sync'
import {
  NavStack,
  balanceActiveWorkspace,
  closePaneInWorkspaces,
  consumeUrlAuthParams,
  deriveProfileName,
  insertPaneIntoWorkspaces,
  mergeRecentDir,
  mutateActiveWorkspace,
  reconcileWorkspacesWithRoster,
  resolveSessionTitle,
  syncDocumentTitleAndBadge,
  updateRatioInActive,
} from './workspace'
import { koreWs } from './ws'

export interface AppStoreSnapshot {
  ready: boolean
  authenticated: boolean
  authError: string | null
  v21Ready: boolean
  model: ObjectModelState
  profiles: ServerProfile[]
  activeProfileId: string | null
  wsState: WsConnState
  rttMs: number | null
  roster: RosterData | null
  sysinfo: Record<string, NodeMetrics>
  activities: ActivityRecord[]
  workspaces: Workspace[]
  activeWorkspaceId: string | null
  mainView: 'workspace' | 'overview'
  savedProjects: SavedProject[]
  prefs: AppPrefs
  seenSeqs: Record<string, number>
  recentDirs: Record<string, string[]>
  sidebarWidth: number
  sidebarCollapsed: boolean
  mobileTab: 'projects' | 'stage' | 'overview'
  nodeFilter: string | null
  searchQuery: string
  hoveredBlockId: string | null
  canGoBack: boolean
  canGoForward: boolean
}

const KV_APP_STATE = 'app_state'
const KV_ACTIVE_PROFILE = 'active_profile_id'
const KV_UI_LAYOUT = 'ui_layout'
const SYSINFO_POLL_MS = 15_000
const UNDO_TTL_MS = 55_000

const listeners = new Set<() => void>()
const nav = new NavStack()
let bootstrapped = false
let sysinfoTimer: ReturnType<typeof setInterval> | null = null
let undoTimer: ReturnType<typeof setTimeout> | null = null

let state: AppStoreSnapshot = {
  ready: false,
  authenticated: false,
  authError: null,
  v21Ready: false,
  model: createEmptyObjectModel(),
  profiles: [],
  activeProfileId: null,
  wsState: 'idle',
  rttMs: null,
  roster: null,
  sysinfo: {},
  activities: [],
  workspaces: [],
  activeWorkspaceId: null,
  mainView: 'workspace',
  savedProjects: [],
  prefs: { ...DEFAULT_PREFS },
  seenSeqs: {},
  recentDirs: {},
  sidebarWidth: 268,
  sidebarCollapsed: false,
  mobileTab: 'stage',
  nodeFilter: null,
  searchQuery: '',
  hoveredBlockId: null,
  canGoBack: false,
  canGoForward: false,
}

function patch(p: Partial<AppStoreSnapshot>): void {
  state = { ...state, ...p }
  for (const fn of listeners) {
    try {
      fn()
    } catch {
      /* ignore */
    }
  }
}

function syncedSnapshot(): SyncedAppState {
  return {
    version: 2,
    workspaces: state.workspaces,
    activeWorkspaceId: state.activeWorkspaceId,
    savedProjects: state.savedProjects,
    prefs: state.prefs,
    seenSeqs: state.seenSeqs,
    recentDirs: state.recentDirs,
  }
}

function persistLocalState(): void {
  idb.setKV(KV_APP_STATE, syncedSnapshot()).catch(() => undefined)
}

function refreshTitleBadge(): void {
  syncDocumentTitleAndBadge({
    roster: state.roster,
    activities: state.activities,
    workspaces: state.workspaces,
    activeWorkspaceId: state.activeWorkspaceId,
    mainView: state.mainView,
    soundEnabled: state.prefs.soundEnabled,
  })
}

const syncCb: SyncCallbacks = {
  getModel: () => state.model,
  setModel: (model) => {
    patch({ model })
  },
  onReady: () => {
    patch({ v21Ready: true })
  },
  onNotification: (note) => {
    if (typeof window !== 'undefined') {
      window.dispatchEvent(new CustomEvent('kore:desktop-notification', { detail: note }))
    }
  },
  onPromptRequested: (callId, prompt) => {
    if (typeof window !== 'undefined') {
      window.dispatchEvent(new CustomEvent('kore:ui-prompt', { detail: { id: callId, ...prompt } }))
    }
  },
  onPromptEnded: (callId) => {
    if (typeof window !== 'undefined') {
      window.dispatchEvent(new CustomEvent('kore:ui-prompt-ended', { detail: { id: callId } }))
    }
  },
}

function setUndoBanner(kind: 'block' | 'window' | 'session', label: string, sessionId: string): void {
  if (undoTimer !== null) clearTimeout(undoTimer)
  const now = Date.now()
  patch({
    model: {
      ...state.model,
      undoCloseBanner: { kind, label, sessionId, createdAt: now, expiresAt: now + UNDO_TTL_MS },
    },
  })
  undoTimer = setTimeout(() => {
    undoTimer = null
    if (state.model.undoCloseBanner) {
      patch({ model: { ...state.model, undoCloseBanner: null } })
    }
  }, UNDO_TTL_MS)
}

function pushNav(mainView: 'workspace' | 'overview', wsId: string | null, paneId: string | null): void {
  nav.push(mainView, wsId, paneId)
  state = { ...state, canGoBack: nav.canBack(), canGoForward: nav.canForward() }
}

function stepNav(delta: -1 | 1): void {
  const entry = nav.step(delta)
  if (!entry) return
  const workspaces =
    entry.workspaceId && entry.paneId
      ? state.workspaces.map((w) =>
          w.id === entry.workspaceId && entry.paneId! in w.panes
            ? { ...w, focusedPaneId: entry.paneId! }
            : w,
        )
      : state.workspaces
  patch({
    workspaces,
    mainView: entry.mainView,
    activeWorkspaceId: entry.workspaceId ?? state.activeWorkspaceId,
    canGoBack: nav.canBack(),
    canGoForward: nav.canForward(),
  })
  refreshTitleBadge()
}

function defaultNodeIp(): string {
  return (
    state.prefs.defaultNodeIp ||
    state.roster?.nodes.find((n) => n.self)?.node_ip ||
    state.roster?.nodes[0]?.node_ip ||
    ''
  )
}

function applyRoster(roster: RosterData): void {
  const { workspaces, activeWorkspaceId } = reconcileWorkspacesWithRoster(
    state.workspaces,
    state.activeWorkspaceId,
    roster,
  )
  patch({ roster, workspaces, activeWorkspaceId })
  refreshTitleBadge()
}

function openPane(
  tab: PaneTab,
  meta: { node_ip: string; cwd: string; title?: string },
  opts?: { split?: 'right' | 'down'; asNewWorkspace?: boolean },
): void {
  const res = insertPaneIntoWorkspaces(
    state.workspaces,
    state.activeWorkspaceId,
    tab,
    { ...meta, node_ip: meta.node_ip || defaultNodeIp() },
    opts,
  )
  pushNav('workspace', res.activeWorkspaceId, res.focusedPaneId)
  patch({
    workspaces: res.workspaces,
    activeWorkspaceId: res.activeWorkspaceId,
    mainView: 'workspace',
    mobileTab: 'stage',
  })
  persistLocalState()
  refreshTitleBadge()
}

function attachWsHandlers(): void {
  koreWs.onStatus((wsState, rttMs) => patch({ wsState, rttMs }))
  koreWs.onWelcome((_welcome, outcome) => {
    if (outcome.needsBootstrap) {
      void runV21Bootstrap(syncCb)
    } else if (!state.v21Ready) {
      patch({ v21Ready: true })
    }
  })
  koreWs.onEvent((frame, gapDetected) => {
    handleIncomingControlEvent(frame.payload, gapDetected, syncCb)
  })
}

async function pullInitialData(): Promise<void> {
  const [rosterRes, sysRes, actRes] = await Promise.allSettled([
    apiGet<RosterData>('/api/v2/roster'),
    apiGet<{ ok: boolean; nodes?: Record<string, NodeMetrics> }>('/api/v2/sysinfo'),
    apiGet<{ ok: boolean; records?: ActivityRecord[] }>('/api/v2/activity'),
  ])
  if (rosterRes.status === 'fulfilled' && rosterRes.value) applyRoster(rosterRes.value)
  if (sysRes.status === 'fulfilled' && sysRes.value.nodes) patch({ sysinfo: sysRes.value.nodes })
  if (actRes.status === 'fulfilled' && Array.isArray(actRes.value.records)) {
    patch({ activities: actRes.value.records })
  }
  refreshTitleBadge()
}

export const appStore = {
  subscribe(listener: () => void): () => void {
    listeners.add(listener)
    return () => listeners.delete(listener)
  },
  getSnapshot(): AppStoreSnapshot {
    return state
  },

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
    const storedFallback = readStoredPrefsFallback()
    const prefs: AppPrefs = { ...DEFAULT_PREFS, ...storedFallback, ...(savedApp?.prefs ?? {}) }
    if (storedFallback.density && !savedApp?.prefs?.density) prefs.density = storedFallback.density
    if (storedFallback.scrollback && !savedApp?.prefs?.scrollback) prefs.scrollback = storedFallback.scrollback
    if (storedFallback.cursorStyle && !savedApp?.prefs?.cursorStyle) prefs.cursorStyle = storedFallback.cursorStyle
    if (storedFallback.language && !savedApp?.prefs?.language) prefs.language = storedFallback.language
    applyThemeToDom(prefs.theme)
    applyDensityToDom(prefs.density)
    applyLanguageToDom(prefs.language)
    patch({
      profiles,
      prefs,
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
      const ok = await appStore.connectProfile(activeProf.baseUrl, activeProf.token, activeProf.name, {
        relayUrl: activeProf.relayUrl,
        hostId: activeProf.hostId,
        tlsFingerprint: activeProf.tlsFingerprint,
      })
      patch({ ready: true, authenticated: ok })
      return
    }
    const sameOrigin = normalizeBaseUrl('')
    setActiveConnection(sameOrigin, '')
    try {
      const r = await apiGet<RosterData>('/api/v2/roster')
      if (r && r.ok !== false) {
        await appStore.connectProfile(sameOrigin, '', 'Local')
        patch({ ready: true })
        return
      }
    } catch {
      /* auth required */
    }
    patch({ ready: true, authenticated: false })
  },

  async connectProfile(
    baseUrl: string,
    token: string,
    name?: string,
    opts?: {
      relayUrl?: string
      hostId?: string
      tlsFingerprint?: string
      profileId?: string
    },
  ): Promise<boolean> {
    const cleanBase = normalizeBaseUrl(baseUrl)
    const cleanToken = (token || '').trim()
    const cleanRelay = (opts?.relayUrl || '').trim().replace(/\/+$/, '') || undefined
    const cleanHostId = (opts?.hostId || '').trim() || undefined
    const isRelay = Boolean(cleanRelay && cleanHostId)

    setActiveConnection(cleanBase, cleanToken, isRelay ? { relayUrl: cleanRelay, hostId: cleanHostId } : undefined)
    patch({ authError: null })

    if (isRelay) {
      // Relay-backed hosts tunnel WS directly via `<relayWsBase>/ws/client/<host_id>?token=...`
      // and bootstrap over v2.1 WS `hello -> welcome -> session.bootstrap` without requiring `/api/v2/roster`.
      koreWs.configure(cleanBase, cleanToken, { relayUrl: cleanRelay, hostId: cleanHostId })
      try {
        await koreWs.waitUntilReady(8_000)
      } catch (err) {
        koreWs.disconnect()
        patch({
          authenticated: false,
          authError: err instanceof Error ? err.message : 'Relay 连接失败，请检查 Relay 地址、Host ID 与 Token',
        })
        return false
      }
    } else {
      try {
        await apiGet<RosterData>('/api/v2/roster')
      } catch (err) {
        patch({ authenticated: false, authError: err instanceof Error ? err.message : 'Connection failed' })
        return false
      }
    }

    const existing =
      (opts?.profileId ? state.profiles.find((p) => p.id === opts.profileId) : undefined) ??
      state.profiles.find(
        (p) =>
          normalizeBaseUrl(p.baseUrl) === cleanBase &&
          (p.relayUrl || '') === (cleanRelay || '') &&
          (p.hostId || '') === (cleanHostId || ''),
      )
    const profile: ServerProfile = {
      id: existing?.id ?? uid('srv'),
      name: deriveProfileName(cleanBase, name || existing?.name || cleanHostId),
      baseUrl: cleanBase,
      token: cleanToken,
      relayUrl: cleanRelay ?? existing?.relayUrl,
      hostId: cleanHostId ?? existing?.hostId,
      tlsFingerprint: opts?.tlsFingerprint ?? existing?.tlsFingerprint,
      lastUsedAt: Date.now(),
    }
    await idb.saveProfile(profile)
    await idb.setKV(KV_ACTIVE_PROFILE, profile.id)
    patch({
      authenticated: true,
      authError: null,
      v21Ready: false,
      model: createEmptyObjectModel(),
      profiles: await idb.getProfiles(),
      activeProfileId: profile.id,
    })
    if (!isRelay) {
      koreWs.configure(cleanBase, cleanToken)
    } else if (koreWs.isWelcomeReady()) {
      void runV21Bootstrap(syncCb)
    }
    if (sysinfoTimer !== null) clearInterval(sysinfoTimer)
    sysinfoTimer = setInterval(() => {
      if (state.authenticated && (typeof document === 'undefined' || document.visibilityState !== 'hidden')) {
        appStore.refreshSysinfo().catch(() => undefined)
      }
    }, SYSINFO_POLL_MS)
    if (isRelay) {
      void pullInitialData().catch(() => undefined)
    } else {
      await pullInitialData()
    }
    return true
  },

  async connectPairingUri(rawUri: string): Promise<{ ok: boolean; error?: string; parsed?: PairingParseResult }> {
    const parsed = parsePairingUri(rawUri)
    if (!parsed.ok) return { ok: false, error: parsed.error, parsed }

    if (parsed.code && !parsed.token) {
      const claimed = await claimPairingCode(parsed, { clientName: 'Kore Web' })
      if (!claimed.ok) {
        patch({ authError: claimed.error })
        return { ok: false, error: claimed.error, parsed }
      }
      const ok = await appStore.connectProfile(
        claimed.baseUrl,
        claimed.token,
        parsed.label || claimed.label,
        {
          relayUrl: parsed.relayUrl,
          hostId: parsed.hostId || claimed.hostId,
          tlsFingerprint: claimed.tlsFingerprint || parsed.fingerprint,
        },
      )
      return ok ? { ok: true, parsed } : { ok: false, error: state.authError || '配对连接失败', parsed }
    }

    const token = parsed.token || ''
    const ok = await appStore.connectProfile(parsed.baseUrl, token, parsed.label, {
      relayUrl: parsed.relayUrl,
      hostId: parsed.hostId,
      tlsFingerprint: parsed.fingerprint,
    })
    return ok ? { ok: true, parsed } : { ok: false, error: state.authError || '配对连接失败', parsed }
  },

  async saveProfileOnly(profile: ServerProfile): Promise<void> {
    await idb.saveProfile(profile)
    patch({ profiles: await idb.getProfiles() })
  },

  async switchProfile(id: string): Promise<boolean> {
    const target = state.profiles.find((p) => p.id === id)
    if (!target) return false
    koreWs.disconnect()
    patch({ roster: null, sysinfo: {}, activities: [], v21Ready: false, model: createEmptyObjectModel() })
    return appStore.connectProfile(target.baseUrl, target.token, target.name, {
      relayUrl: target.relayUrl,
      hostId: target.hostId,
      tlsFingerprint: target.tlsFingerprint,
      profileId: target.id,
    })
  },

  async syncNow(): Promise<void> {
    const tasks: Array<Promise<unknown>> = [
      appStore.refreshRoster().catch(() => undefined),
      appStore.refreshSysinfo().catch(() => undefined),
    ]
    if (koreWs.isWelcomeReady()) {
      tasks.push(runV21Bootstrap(syncCb))
    }
    await Promise.all(tasks)
  },

  async removeProfile(id: string): Promise<void> {
    await idb.deleteProfile(id)
    const profiles = await idb.getProfiles()
    if (state.activeProfileId === id) {
      koreWs.disconnect()
      patch({ profiles, activeProfileId: null, authenticated: false, roster: null, v21Ready: false })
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

  // -------------------------------------------------------------------------
  // Native v2.1 Object Model Actions
  // -------------------------------------------------------------------------

  async createSession(opts?: {
    label?: string
    cwd?: string
    host?: string
    provider?: string
    command?: string[]
    flavor?: PanelFlavorInput
    panelConfig?: PanelConfig
  }): Promise<boolean> {
    const normalizedHost = normalizeBlockHost(opts?.host, state.model, state.roster?.nodes)
    try {
      const res = await koreRpc.sessionCreate({
        label: opts?.label,
        initial_windows: [
          {
            window_label: opts?.label,
            layout: panelLayoutSpec({
              flavor: opts?.flavor,
              panel_config: opts?.panelConfig,
              label: opts?.label,
              cwd: opts?.cwd,
              host: normalizedHost,
              provider: opts?.provider,
              command: opts?.command,
            }),
          },
        ],
      })
      const attached = await koreRpc.sessionAttach(res.session_id)
      const next = applySessionView({ ...state.model, activeSessionId: res.session_id }, attached.view)
      patch({ model: next, mainView: 'workspace', mobileTab: 'stage' })
      return true
    } catch {
      if (opts?.flavor && !isTerminalFlavor(opts.flavor)) {
        const next = insertLocalPolymorphicWindow(state.model, {
          windowId: `local:window:${uid('w')}`,
          blockId: `local:block:${uid('b')}`,
          layerId: `local:layer:${uid('l')}`,
          flavor: opts.flavor,
          label: opts.label,
          panelConfig: opts.panelConfig,
          hostId: normalizedHost,
        })
        patch({ model: next, mainView: 'workspace', mobileTab: 'stage' })
        return true
      }
      return false
    }
  },

  async destroySession(sessionId: string, undoable = true): Promise<boolean> {
    const label = state.model.sessions.find((s) => s.session_id === sessionId)?.label || 'Session'
    try {
      await koreRpc.sessionDestroy(sessionId, undoable)
      if (undoable) setUndoBanner('session', label, sessionId)
      return true
    } catch {
      return false
    }
  },

  async renameSession(sessionId: string, label: string): Promise<void> {
    await koreRpc.sessionSetLabel(sessionId, label.trim())
  },

  async selectSession(sessionId: string): Promise<void> {
    patch({
      model: { ...state.model, activeSessionId: sessionId },
      mainView: 'workspace',
      mobileTab: 'stage',
    })
    if (!(sessionId in state.model.views)) {
      try {
        const res = await koreRpc.sessionAttach(sessionId)
        patch({ model: applySessionView(state.model, res.view) })
      } catch {
        scheduleSessionViewFetch(sessionId, syncCb)
      }
    }
  },

  async createWindow(opts?: {
    sessionId?: string
    label?: string
    cwd?: string
    host?: string
    provider?: string
    command?: string[]
    flavor?: PanelFlavorInput
    panelConfig?: PanelConfig
  }): Promise<boolean> {
    const normalizedHost = normalizeBlockHost(opts?.host, state.model, state.roster?.nodes)
    const sid = opts?.sessionId ?? getActiveSessionView(state.model)?.session_id ?? state.model.sessions[0]?.session_id
    if (!sid) {
      return appStore.createSession({
        label: opts?.label,
        cwd: opts?.cwd,
        host: normalizedHost,
        provider: opts?.provider,
        command: opts?.command,
        flavor: opts?.flavor,
        panelConfig: opts?.panelConfig,
      })
    }
    try {
      await koreRpc.windowCreate({
        session_id: sid,
        window_label: opts?.label,
        layout: panelLayoutSpec({
          flavor: opts?.flavor,
          panel_config: opts?.panelConfig,
          label: opts?.label,
          cwd: opts?.cwd,
          host: normalizedHost,
          provider: opts?.provider,
          command: opts?.command,
        }),
        focus: true,
      })
      scheduleSessionViewFetch(sid, syncCb)
      patch({ mainView: 'workspace', mobileTab: 'stage' })
      return true
    } catch {
      if (opts?.flavor && !isTerminalFlavor(opts.flavor)) {
        const next = insertLocalPolymorphicWindow(state.model, {
          sessionId: sid,
          windowId: `local:window:${uid('w')}`,
          blockId: `local:block:${uid('b')}`,
          layerId: `local:layer:${uid('l')}`,
          flavor: opts.flavor,
          label: opts.label,
          panelConfig: opts.panelConfig,
          hostId: normalizedHost,
        })
        patch({ model: next, mainView: 'workspace', mobileTab: 'stage' })
        return true
      }
      return false
    }
  },

  async closeWindow(sessionId: string, windowId: string, undoable = true): Promise<boolean> {
    const win = state.model.views[sessionId]?.windows.find((w) => w.window_id === windowId)
    if (isLocalVirtualId(windowId)) {
      const view = state.model.views[sessionId]
      if (!view) return false
      const windows = view.windows.filter((w) => w.window_id !== windowId)
      const nextActive = view.active_window_id === windowId ? windows[0]?.window_id ?? null : view.active_window_id
      patch({
        model: {
          ...state.model,
          views: { ...state.model.views, [sessionId]: { ...view, active_window_id: nextActive, windows } },
        },
      })
      return true
    }
    try {
      await koreRpc.windowClose({ session_id: sessionId, window_id: windowId, undoable })
      if (undoable) setUndoBanner('window', win?.label || 'Tab', sessionId)
      scheduleSessionViewFetch(sessionId, syncCb)
      return true
    } catch {
      return false
    }
  },

  async focusWindow(sessionId: string, windowId: string): Promise<void> {
    const view = state.model.views[sessionId]
    const nextViews = view
      ? { ...state.model.views, [sessionId]: { ...view, active_window_id: windowId } }
      : state.model.views
    patch({
      model: { ...state.model, activeSessionId: sessionId, views: nextViews },
      mainView: 'workspace',
      mobileTab: 'stage',
    })
    if (isLocalVirtualId(windowId)) return
    try {
      await koreRpc.windowFocus(sessionId, windowId)
    } catch {
      scheduleSessionViewFetch(sessionId, syncCb)
    }
  },

  async renameWindow(sessionId: string, windowId: string, label: string): Promise<void> {
    const trimmed = label.trim()
    const view = state.model.views[sessionId]
    if (view && trimmed) {
      patch({
        model: {
          ...state.model,
          views: {
            ...state.model.views,
            [sessionId]: {
              ...view,
              windows: view.windows.map((w) => (w.window_id === windowId ? { ...w, label: trimmed } : w)),
            },
          },
        },
      })
    }
    await koreRpc.windowSetLabel(sessionId, windowId, trimmed)
  },

  async moveWindow(sessionId: string, windowId: string, beforeWindowId?: string): Promise<void> {
    const view = state.model.views[sessionId]
    if (view) {
      const target = view.windows.find((w) => w.window_id === windowId)
      if (target) {
        const rest = view.windows.filter((w) => w.window_id !== windowId)
        if (beforeWindowId) {
          const idx = rest.findIndex((w) => w.window_id === beforeWindowId)
          if (idx >= 0) rest.splice(idx, 0, target)
          else rest.push(target)
        } else {
          rest.push(target)
        }
        patch({
          model: {
            ...state.model,
            views: { ...state.model.views, [sessionId]: { ...view, windows: rest } },
          },
        })
      }
    }
    try {
      await koreRpc.windowMove({ session_id: sessionId, window_id: windowId, before_window_id: beforeWindowId })
    } catch {
      scheduleSessionViewFetch(sessionId, syncCb)
    }
  },

  async focusNextWindow(sessionId?: string): Promise<void> {
    const sv = sessionId ? state.model.views[sessionId] : getActiveSessionView(state.model)
    if (!sv || sv.windows.length <= 1) return
    try {
      await koreRpc.windowFocusNext(sv.session_id, true)
      scheduleSessionViewFetch(sv.session_id, syncCb)
    } catch {
      const idx = sv.windows.findIndex((w) => w.window_id === sv.active_window_id)
      const next = sv.windows[(idx + 1 + sv.windows.length) % sv.windows.length]
      if (next) void appStore.focusWindow(sv.session_id, next.window_id)
    }
  },

  async focusPreviousWindow(sessionId?: string): Promise<void> {
    const sv = sessionId ? state.model.views[sessionId] : getActiveSessionView(state.model)
    if (!sv || sv.windows.length <= 1) return
    try {
      await koreRpc.windowFocusPrevious(sv.session_id, true)
      scheduleSessionViewFetch(sv.session_id, syncCb)
    } catch {
      const idx = sv.windows.findIndex((w) => w.window_id === sv.active_window_id)
      const prev = sv.windows[(idx - 1 + sv.windows.length) % sv.windows.length]
      if (prev) void appStore.focusWindow(sv.session_id, prev.window_id)
    }
  },

  async renameBlock(sessionId: string, blockId: string, label: string): Promise<void> {
    const trimmed = label.trim()
    const view = state.model.views[sessionId]
    if (view && trimmed) {
      patch({
        model: {
          ...state.model,
          views: {
            ...state.model.views,
            [sessionId]: {
              ...view,
              windows: view.windows.map((w) => ({
                ...w,
                layers: w.layers.map((l) => ({
                  ...l,
                  blocks: l.blocks.map((b) => (b.block_id === blockId ? { ...b, label: trimmed } : b)),
                })),
              })),
            },
          },
        },
      })
    }
    if (isLocalVirtualId(blockId)) return
    await koreRpc.paneSetLabel(sessionId, blockId, trimmed)
  },

  async setBlockConfig(
    sessionId: string,
    blockId: string,
    panelConfig: PanelConfig | null,
    merge = true,
  ): Promise<void> {
    const nextModel = updateBlockConfigInModel(state.model, sessionId, blockId, panelConfig, merge)
    if (nextModel !== state.model) {
      patch({ model: nextModel })
    }
    if (isLocalVirtualId(sessionId) || isLocalVirtualId(blockId)) return
    try {
      await koreRpc.paneSetConfig({
        session_id: sessionId,
        block_id: blockId,
        panel_config: panelConfig,
        merge,
      })
    } catch {
      // Legacy daemon without `session.set_block_config` keeps local optimistic state cleanly.
    }
  },

  async clearTerminal(sessionId: string | undefined, blockId: string, paneId?: string): Promise<void> {
    if (typeof window !== 'undefined') {
      window.dispatchEvent(new CustomEvent('kore:term-action', { detail: { blockId, paneId, action: 'clear' } }))
    }
    if (sessionId && blockId) {
      try {
        await koreRpc.blockMethod({ session_id: sessionId, block_id: blockId, method: 'clear', args: {} })
      } catch {
        /* local xterm already cleared */
      }
    }
  },

  async resetTerminal(sessionId: string | undefined, blockId: string, paneId?: string): Promise<void> {
    if (typeof window !== 'undefined') {
      window.dispatchEvent(new CustomEvent('kore:term-action', { detail: { blockId, paneId, action: 'reset' } }))
    }
    if (sessionId && blockId) {
      try {
        await koreRpc.blockMethod({ session_id: sessionId, block_id: blockId, method: 'reset', args: {} })
      } catch {
        /* local xterm already reset */
      }
    }
  },

  async detachBlock(sessionId: string, blockId: string): Promise<boolean> {
    try {
      await koreRpc.paneDetach(sessionId, blockId)
      scheduleSessionViewFetch(sessionId, syncCb)
      return true
    } catch {
      return false
    }
  },

  async focusPaneDirection(direction: FocusDirection, sessionId?: string): Promise<void> {
    const sv = sessionId ? state.model.views[sessionId] : getActiveSessionView(state.model)
    if (!sv) return
    try {
      await koreRpc.paneFocusDirection(sv.session_id, direction, false)
      scheduleSessionViewFetch(sv.session_id, syncCb)
    } catch {
      /* ignore */
    }
  },

  async focusNextPane(sessionId?: string): Promise<void> {
    const sv = sessionId ? state.model.views[sessionId] : getActiveSessionView(state.model)
    if (!sv) return
    try {
      await koreRpc.paneFocusNext(sv.session_id, true)
      scheduleSessionViewFetch(sv.session_id, syncCb)
    } catch {
      /* ignore */
    }
  },

  async focusPreviousPane(sessionId?: string): Promise<void> {
    const sv = sessionId ? state.model.views[sessionId] : getActiveSessionView(state.model)
    if (!sv) return
    try {
      await koreRpc.paneFocusPrevious(sv.session_id, true)
      scheduleSessionViewFetch(sv.session_id, syncCb)
    } catch {
      /* ignore */
    }
  },

  async splitPane(
    direction: SplitDirection,
    anchorBlockId?: string,
    opts?: {
      flavor?: PanelFlavorInput
      panelConfig?: PanelConfig
      cwd?: string
      host?: string
      provider?: string
      command?: string[]
      label?: string
    },
  ): Promise<boolean> {
    const normalizedHost = normalizeBlockHost(opts?.host, state.model, state.roster?.nodes)
    try {
      const ok = await v21SplitBlock(
        state.model,
        { direction, anchorBlockId, ...opts, host: normalizedHost },
        syncCb,
      )
      if (ok) {
        patch({ mainView: 'workspace', mobileTab: 'stage' })
      }
      return ok
    } catch {
      if (opts?.flavor && !isTerminalFlavor(opts.flavor)) {
        const loc = anchorBlockId ? findBlockLocation(state.model, anchorBlockId) : null
        const sv = loc ? state.model.views[loc.sessionId] : getActiveSessionView(state.model)
        const win = loc
          ? sv?.windows.find((w) => w.window_id === loc.windowId) ?? null
          : getActiveWindowView(state.model)
        if (sv && win) {
          const next = splitWithLocalPolymorphicBlock(state.model, {
            sessionId: sv.session_id,
            windowId: win.window_id,
            anchorBlockId: anchorBlockId ?? win.focused_block_id ?? undefined,
            blockId: `local:block:${uid('b')}`,
            splitId: `local:split:${uid('sp')}`,
            direction,
            flavor: opts.flavor,
            label: opts.label,
            panelConfig: opts.panelConfig,
            hostId: normalizedHost,
          })
          patch({ model: next, mainView: 'workspace', mobileTab: 'stage' })
          return true
        }
      }
      return false
    }
  },

  async closeBlock(sessionId: string, blockId: string, undoable = true): Promise<boolean> {
    const loc = findBlockLocation(state.model, blockId)
    const label = state.model.blockMeta[blockId]?.title || loc?.block.label || 'Panel'
    if (isLocalVirtualId(blockId)) {
      patch({ model: closeLocalBlockInModel(state.model, sessionId, blockId) })
      return true
    }
    try {
      await koreRpc.paneClose({ session_id: sessionId, block_id: blockId, undoable })
      if (undoable) setUndoBanner('block', label, sessionId)
      scheduleSessionViewFetch(sessionId, syncCb)
      return true
    } catch {
      return false
    }
  },

  async focusBlock(
    sessionId: string,
    blockId: string,
    opts?: { preserveForwardStack?: boolean },
  ): Promise<void> {
    const loc = findBlockLocation(state.model, blockId)
    let nextModel = markBlockRead(state.model, blockId)
    if (loc) {
      nextModel = recordFocusPlace(
        nextModel,
        {
          sessionId: loc.sessionId,
          windowId: loc.windowId,
          blockId,
        },
        { preserveForwardStack: opts?.preserveForwardStack },
      )
      const view = nextModel.views[loc.sessionId]
      if (view) {
        nextModel = {
          ...nextModel,
          activeSessionId: loc.sessionId,
          views: {
            ...nextModel.views,
            [loc.sessionId]: {
              ...view,
              active_window_id: loc.windowId,
              windows: view.windows.map((w) =>
                w.window_id === loc.windowId ? { ...w, focused_block_id: blockId } : w,
              ),
            },
          },
        }
      }
    }
    patch({ model: nextModel, mainView: 'workspace', mobileTab: 'stage' })
    if (isLocalVirtualId(blockId) || isLocalVirtualId(sessionId)) return
    try {
      await koreRpc.paneFocus(sessionId, blockId)
      if (!loc || isTerminalFlavor(loc.block.flavor)) {
        await koreRpc.paneOwn(sessionId, [blockId], 'take')
      }
    } catch {
      /* ignore transient focus errors */
    }
  },

  async focusHistoryBack(): Promise<void> {
    const curSv = getActiveSessionView(state.model)
    const curWin = getActiveWindowView(state.model)
    const currentPlace =
      curSv && curWin && curWin.focused_block_id
        ? {
            sessionId: curSv.session_id,
            windowId: curWin.window_id,
            blockId: curWin.focused_block_id,
          }
        : null

    try {
      const res = await koreRpc.focusHistoryReverse({
        cursor: state.model.focusHistoryCursor ?? undefined,
      })
      if (res.reversed && res.session_id && res.block_id) {
        const nextForward = currentPlace
          ? [...state.model.focusForwardStack, currentPlace].slice(-64)
          : state.model.focusForwardStack
        patch({
          model: {
            ...state.model,
            focusHistoryCursor: res.cursor ?? null,
            focusForwardStack: nextForward,
          },
          canGoForward: nextForward.length > 0 || nav.canForward(),
        })
        scheduleSessionViewFetch(res.session_id, syncCb)
        return
      }
    } catch {
      /* fall through to local nav */
    }
    stepNav(-1)
  },

  async focusHistoryForward(): Promise<void> {
    const stack = state.model.focusForwardStack
    if (stack.length > 0) {
      const next = stack[stack.length - 1]
      const rest = stack.slice(0, -1)
      patch({
        model: { ...state.model, focusForwardStack: rest, focusHistoryCursor: null },
        canGoForward: rest.length > 0 || nav.canForward(),
      })
      await appStore.focusBlock(next.sessionId, next.blockId, { preserveForwardStack: true })
      return
    }
    stepNav(1)
  },

  async toggleZoomBlock(sessionId?: string, blockId?: string): Promise<void> {
    const sv = sessionId ? state.model.views[sessionId] : getActiveSessionView(state.model)
    if (!sv) {
      appStore.toggleZoomPane()
      return
    }
    const win = getActiveWindowView({ ...state.model, activeSessionId: sv.session_id })
    const targetBlock = blockId ?? win?.focused_block_id ?? undefined
    try {
      await koreRpc.paneZoom({ session_id: sv.session_id, block_id: targetBlock })
      scheduleSessionViewFetch(sv.session_id, syncCb)
    } catch {
      appStore.toggleZoomPane()
    }
  },

  async floatBlock(sessionId: string, blockId: string, bounds?: Rect): Promise<boolean> {
    const win = state.model.views[sessionId]?.windows.find((w) =>
      w.layers.some((l) => l.blocks.some((b) => b.block_id === blockId)),
    )
    const rect = bounds ?? defaultFloatingBounds(getFloatingLayers(win ?? null).length)
    try {
      await koreRpc.paneFloat(sessionId, blockId, rect)
      scheduleSessionViewFetch(sessionId, syncCb)
      return true
    } catch {
      return false
    }
  },

  async unfloatBlock(sessionId: string, blockId: string): Promise<boolean> {
    try {
      return await v21UnfloatBlock(state.model, sessionId, blockId, syncCb)
    } catch {
      return false
    }
  },

  async resizeLayer(sessionId: string, layerId: string, bounds: Rect, commit = true): Promise<void> {
    const sv = state.model.views[sessionId]
    if (sv) {
      patch({
        model: {
          ...state.model,
          views: {
            ...state.model.views,
            [sessionId]: {
              ...sv,
              windows: sv.windows.map((w) => ({
                ...w,
                layers: w.layers.map((l) => (l.layer_id === layerId ? { ...l, bounds } : l)),
              })),
            },
          },
        },
      })
    }
    if (commit) {
      try {
        await koreRpc.layerResize(sessionId, layerId, bounds)
      } catch {
        scheduleSessionViewFetch(sessionId, syncCb)
      }
    }
  },

  async setLayerState(sessionId: string, layerId: string, nextState: LayerState, focus?: boolean): Promise<void> {
    try {
      await v21SetLayerState(sessionId, layerId, nextState, focus, syncCb)
    } catch {
      scheduleSessionViewFetch(sessionId, syncCb)
    }
  },

  async raiseLayer(sessionId: string, layerId: string): Promise<void> {
    try {
      await koreRpc.layerRaise(sessionId, layerId)
      scheduleSessionViewFetch(sessionId, syncCb)
    } catch {
      /* ignore */
    }
  },

  async lowerLayer(sessionId: string, layerId: string): Promise<void> {
    try {
      await koreRpc.layerLower(sessionId, layerId)
      scheduleSessionViewFetch(sessionId, syncCb)
    } catch {
      /* ignore */
    }
  },

  async createFloatingLayer(opts?: {
    sessionId?: string
    windowId?: string
    flavor?: PanelFlavorInput
    panelConfig?: PanelConfig
    cwd?: string
    host?: string
    label?: string
    provider?: string
    command?: string[]
    bounds?: Rect
  }): Promise<boolean> {
    const sv = opts?.sessionId ? state.model.views[opts.sessionId] : getActiveSessionView(state.model)
    if (!sv) return false
    const win =
      (opts?.windowId ? sv.windows.find((w) => w.window_id === opts.windowId) : null) ??
      getActiveWindowView({ ...state.model, activeSessionId: sv.session_id })
    const bounds = opts?.bounds ?? defaultFloatingBounds(getFloatingLayers(win ?? null).length)
    const normalizedHost = normalizeBlockHost(opts?.host, state.model, state.roster?.nodes)
    try {
      await koreRpc.layerCreate({
        session_id: sv.session_id,
        window_id: win?.window_id,
        bounds,
        layout: panelLayoutSpec({
          flavor: opts?.flavor,
          panel_config: opts?.panelConfig,
          label: opts?.label,
          cwd: opts?.cwd || state.prefs.defaultCwd || undefined,
          host: normalizedHost,
          provider: opts?.provider,
          command: opts?.command,
        }),
        focus: true,
      })
      scheduleSessionViewFetch(sv.session_id, syncCb)
      patch({ mainView: 'workspace', mobileTab: 'stage' })
      return true
    } catch {
      if (win && opts?.flavor && !isTerminalFlavor(opts.flavor)) {
        const next = addLocalFloatingPolymorphicBlock(state.model, {
          sessionId: sv.session_id,
          windowId: win.window_id,
          layerId: `local:layer:${uid('fl')}`,
          blockId: `local:block:${uid('b')}`,
          bounds,
          flavor: opts.flavor,
          label: opts.label,
          panelConfig: opts.panelConfig,
          hostId: normalizedHost,
        })
        patch({ model: next, mainView: 'workspace', mobileTab: 'stage' })
        return true
      }
      return false
    }
  },

  async closeLayer(sessionId: string, layerId: string): Promise<void> {
    if (isLocalVirtualId(layerId)) {
      const sv = state.model.views[sessionId]
      if (!sv) return
      const nextWindows = sv.windows.map((w) => ({
        ...w,
        layers: w.layers.filter((l) => l.layer_id !== layerId),
      }))
      patch({
        model: { ...state.model, views: { ...state.model.views, [sessionId]: { ...sv, windows: nextWindows } } },
      })
      return
    }
    try {
      await koreRpc.layerClose(sessionId, layerId)
      scheduleSessionViewFetch(sessionId, syncCb)
    } catch {
      /* ignore */
    }
  },

  async resizeSplit(sessionId: string, windowId: string, splitId: string, ratio: number, commit = false): Promise<void> {
    const sv = state.model.views[sessionId]
    if (!sv) return
    const win = sv.windows.find((w) => w.window_id === windowId)
    if (!win) return
    const clamped = clamp(ratio, 0.12, 0.88)

    let adj: { direction: SplitDirection; beforeBlockId: string; afterBlockId: string } | null = null
    const nextWindows = sv.windows.map((w) => {
      if (w.window_id !== windowId) return w
      return {
        ...w,
        layers: w.layers.map((l) => {
          if (!l.layout) return l
          if (!adj) adj = findSplitAdjacentBlocks(l.layout, splitId)
          const updated = updateSplitRatioInLayout(l.layout, splitId, clamped)
          return updated === l.layout ? l : { ...l, layout: updated }
        }),
      }
    })
    patch({
      model: {
        ...state.model,
        views: { ...state.model.views, [sessionId]: { ...sv, windows: nextWindows } },
      },
    })

    if (commit && adj && !isLocalVirtualId(splitId)) {
      const target = adj as { direction: SplitDirection; beforeBlockId: string; afterBlockId: string }
      if (isLocalVirtualId(target.beforeBlockId) || isLocalVirtualId(target.afterBlockId)) return
      try {
        await koreRpc.paneResize({
          session_id: sessionId,
          direction: target.direction,
          before_block_id: target.beforeBlockId,
          after_block_id: target.afterBlockId,
          ratio: clamped,
        })
      } catch {
        scheduleSessionViewFetch(sessionId, syncCb)
      }
    }
  },

  async swapBlocks(sessionId: string, blockId: string, otherBlockId: string): Promise<void> {
    try {
      await koreRpc.paneSwap(sessionId, blockId, otherBlockId)
      scheduleSessionViewFetch(sessionId, syncCb)
    } catch {
      /* ignore */
    }
  },

  async undoClose(): Promise<boolean> {
    try {
      const res = await koreRpc.undoClose()
      if (undoTimer !== null) {
        clearTimeout(undoTimer)
        undoTimer = null
      }
      patch({ model: { ...state.model, undoCloseBanner: null } })
      if (res.session_id) scheduleSessionViewFetch(res.session_id, syncCb)
      else void runV21Bootstrap(syncCb)
      return Boolean(res.block_id || res.window_id || res.session_id)
    } catch {
      return false
    }
  },

  dismissUndoBanner(): void {
    if (undoTimer !== null) {
      clearTimeout(undoTimer)
      undoTimer = null
    }
    if (state.model.undoCloseBanner) {
      patch({ model: { ...state.model, undoCloseBanner: null } })
    }
  },

  recordTermEvent(blockId: string, payload: Record<string, unknown>): void {
    const res = applyTermMetadataEvent(state.model, blockId, payload)
    if (res.model !== state.model) {
      patch({ model: res.model })
    }
    if (res.desktopNotification && typeof window !== 'undefined') {
      window.dispatchEvent(new CustomEvent('kore:desktop-notification', { detail: res.desktopNotification }))
    }
  },

  // -------------------------------------------------------------------------
  // Local / Secondary Views & Workspace Compatibility Helpers
  // -------------------------------------------------------------------------

  openSession(sess: SessionBlock, opts?: { split?: 'right' | 'down'; asNewWorkspace?: boolean }): void {
    const loc = sess.entity_id ? findBlockLocation(state.model, sess.entity_id) : null
    if (loc && !opts?.split && !opts?.asNewWorkspace) {
      void appStore.focusBlock(loc.sessionId, loc.block.block_id)
      return
    }
    const cwd = sess.live_cwd || sess.cwd || ''
    openPane(
      {
        id: `pane-${sess.entity_id || uid('term')}`,
        kind: 'terminal',
        node_ip: sess.node_ip,
        name: sess.name,
        entity_id: sess.entity_id,
        cwd,
        provider: sess.detected_provider || sess.provider,
        ephemeral: sess.ephemeral,
      },
      { node_ip: sess.node_ip, cwd, title: appStore.sessionTitle(sess) },
      opts,
    )
  },

  async launchTerminal(opts?: {
    node_ip?: string
    cwd?: string
    name?: string
    provider?: string
    command?: string[]
    split?: 'right' | 'down'
    asNewWorkspace?: boolean
  }): Promise<boolean> {
    const effectiveCwd = opts?.cwd || state.prefs.defaultCwd || undefined
    const normalizedHost = normalizeBlockHost(opts?.node_ip, state.model, state.roster?.nodes)
    if (state.v21Ready) {
      if (opts?.split && state.model.sessions.length > 0) {
        const ok = await appStore.splitPane(opts.split === 'down' ? 'vertical' : 'horizontal', undefined, {
          cwd: effectiveCwd,
          host: normalizedHost,
          provider: opts.provider,
          command: opts.command,
          label: opts.name,
        })
        if (ok) return true
      } else if (opts?.asNewWorkspace || state.model.sessions.length === 0) {
        const ok = await appStore.createSession({
          label: opts?.name,
          cwd: effectiveCwd,
          host: normalizedHost,
          provider: opts?.provider,
          command: opts?.command,
        })
        if (ok) return true
      } else {
        const ok = await appStore.createWindow({
          label: opts?.name,
          cwd: effectiveCwd,
          host: normalizedHost,
          provider: opts?.provider,
          command: opts?.command,
        })
        if (ok) return true
      }
    }

    const nodeIp = opts?.node_ip || defaultNodeIp()
    const cwd = opts?.cwd || state.prefs.defaultCwd || ''
    const res = await createBlock({
      node_ip: nodeIp || undefined,
      cwd: cwd || undefined,
      name: opts?.name,
      provider: opts?.provider,
      command: opts?.command,
    })
    if (!res.ok) return false
    const resolvedCwd = res.cwd || cwd
    if (resolvedCwd) {
      patch({ recentDirs: mergeRecentDir(state.recentDirs, res.node_ip || nodeIp || 'local', resolvedCwd) })
    }
    openPane(
      {
        id: `pane-${res.entity_id || uid('term')}`,
        kind: 'terminal',
        node_ip: res.node_ip || nodeIp,
        name: res.name,
        entity_id: res.entity_id,
        cwd: resolvedCwd,
        provider: opts?.provider,
        ephemeral: res.ephemeral,
      },
      { node_ip: res.node_ip || nodeIp, cwd: resolvedCwd },
      { split: opts?.split, asNewWorkspace: opts?.asNewWorkspace },
    )
    appStore.refreshRoster().catch(() => undefined)
    return true
  },

  openFiles(
    node_ip: string,
    path: string,
    opts?: {
      split?: 'right' | 'down'
      floating?: boolean
      sessionId?: string
      anchorBlockId?: string
      label?: string
    },
  ): void {
    const clean = normalizePath(path || '~')
    const ip = node_ip || defaultNodeIp()
    const panelConfig: PanelConfig = { path: clean, ...(ip ? { node_ip: ip } : {}) }
    const label = opts?.label || basenamePath(clean) || 'Files'
    if (state.v21Ready || state.model.sessions.length > 0) {
      if (opts?.floating) {
        void appStore.createFloatingLayer({
          sessionId: opts.sessionId,
          flavor: 'file',
          label,
          host: ip || undefined,
          panelConfig,
        })
        return
      }
      if (opts?.split) {
        void appStore.splitPane(opts.split === 'down' ? 'vertical' : 'horizontal', opts.anchorBlockId, {
          flavor: 'file',
          label,
          host: ip || undefined,
          panelConfig,
        })
        return
      }
      void appStore.createWindow({
        sessionId: opts?.sessionId,
        flavor: 'file',
        label,
        host: ip || undefined,
        panelConfig,
      })
      return
    }
    openPane(
      { id: uid('files'), kind: 'files', node_ip: ip, root: clean, path: clean },
      { node_ip: ip, cwd: clean, title: label },
      opts,
    )
  },

  openBrowser(
    url: string,
    opts?: {
      node_ip?: string
      split?: 'right' | 'down'
      floating?: boolean
      sessionId?: string
      anchorBlockId?: string
      label?: string
    },
  ): void {
    const ip = opts?.node_ip || defaultNodeIp()
    const trimmed = (url || '').trim()
    const panelConfig: PanelConfig = { ...(trimmed ? { url: trimmed } : {}), ...(ip ? { node_ip: ip } : {}) }
    const label = opts?.label || trimmed || 'Browser'
    if (state.v21Ready || state.model.sessions.length > 0) {
      if (opts?.floating) {
        void appStore.createFloatingLayer({
          sessionId: opts.sessionId,
          flavor: 'browser',
          label,
          host: ip || undefined,
          panelConfig,
        })
        return
      }
      if (opts?.split) {
        void appStore.splitPane(opts.split === 'down' ? 'vertical' : 'horizontal', opts.anchorBlockId, {
          flavor: 'browser',
          label,
          host: ip || undefined,
          panelConfig,
        })
        return
      }
      void appStore.createWindow({
        sessionId: opts?.sessionId,
        flavor: 'browser',
        label,
        host: ip || undefined,
        panelConfig,
      })
      return
    }
    openPane({ id: uid('web'), kind: 'browser', node_ip: ip, url: trimmed }, { node_ip: ip, cwd: '', title: label }, opts)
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
    persistLocalState()
    refreshTitleBadge()
  },

  closePane(paneId: string): void {
    const res = closePaneInWorkspaces(state.workspaces, state.activeWorkspaceId, paneId)
    if (!res) return
    patch(res)
    persistLocalState()
    refreshTitleBadge()
  },

  focusPane(paneId: string): void {
    const ws = state.workspaces.find((w) => paneId in w.panes)
    if (!ws || (ws.focusedPaneId === paneId && state.activeWorkspaceId === ws.id && state.mainView === 'workspace')) {
      return
    }
    pushNav('workspace', ws.id, paneId)
    patch({
      workspaces: state.workspaces.map((w) =>
        w.id === ws.id ? { ...w, focusedPaneId: paneId, updatedAt: Date.now() } : w,
      ),
      activeWorkspaceId: ws.id,
      mainView: 'workspace',
    })
    persistLocalState()
    refreshTitleBadge()
  },

  toggleZoomPane(paneId?: string): void {
    const next = mutateActiveWorkspace(state.workspaces, state.activeWorkspaceId, (ws) => {
      const target = paneId || ws.focusedPaneId
      if (!target || !(target in ws.panes)) return null
      return { ...ws, zoomedPaneId: ws.zoomedPaneId === target ? null : target, focusedPaneId: target, updatedAt: Date.now() }
    })
    if (next) {
      patch({ workspaces: next })
      persistLocalState()
    }
  },

  setSplitRatio(splitId: string, ratio: number): void {
    const next = updateRatioInActive(state.workspaces, state.activeWorkspaceId, splitId, ratio)
    if (next) {
      patch({ workspaces: next })
      persistLocalState()
    }
  },

  async balanceSplits(): Promise<void> {
    const sv = getActiveSessionView(state.model)
    const win = getActiveWindowView(state.model)
    const tiled = getTiledLayer(win)
    if (sv && win && tiled?.layout) {
      const updates = collectBalancedSplitUpdates(tiled.layout)
      if (updates.length > 0) {
        const balanced = balanceLayoutRatios(tiled.layout)
        patch({
          model: {
            ...state.model,
            views: {
              ...state.model.views,
              [sv.session_id]: {
                ...sv,
                windows: sv.windows.map((w) =>
                  w.window_id !== win.window_id
                    ? w
                    : {
                        ...w,
                        layers: w.layers.map((l) =>
                          l.layer_id === tiled.layer_id ? { ...l, layout: balanced } : l,
                        ),
                      },
                ),
              },
            },
          },
        })
        try {
          for (const u of updates) {
            await koreRpc.paneResize({
              session_id: sv.session_id,
              direction: u.direction,
              before_block_id: u.beforeBlockId,
              after_block_id: u.afterBlockId,
              ratio: u.ratio,
            })
          }
        } catch {
          /* refresh authoritative view below */
        }
        scheduleSessionViewFetch(sv.session_id, syncCb)
        return
      }
    }

    const next = balanceActiveWorkspace(state.workspaces, state.activeWorkspaceId)
    if (next) {
      patch({ workspaces: next })
      persistLocalState()
    }
  },

  navigateBack(): void {
    void appStore.focusHistoryBack()
  },
  navigateForward(): void {
    void appStore.focusHistoryForward()
  },

  setPrefs(p: Partial<AppPrefs>): void {
    const prefs: AppPrefs = { ...state.prefs, ...p }
    if (p.theme) applyThemeToDom(prefs.theme)
    if (p.density) applyDensityToDom(prefs.density)
    if (p.language) applyLanguageToDom(prefs.language)
    persistTerminalLocalPrefs(p)
    patch({ prefs })
    persistLocalState()
  },

  togglePinProject(node_ip: string, cwd: string): void {
    const key = projectKey(node_ip, cwd)
    const exists = state.savedProjects.some((p) => p.key === key)
    const savedProjects = exists
      ? state.savedProjects.map((p) => (p.key === key ? { ...p, pinned: !p.pinned } : p))
      : [...state.savedProjects, { key, node_ip, cwd: normalizePath(cwd), pinned: true }]
    patch({ savedProjects })
    persistLocalState()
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

  setMobileTab(t: 'projects' | 'stage' | 'overview'): void {
    patch({ mobileTab: t, mainView: t === 'overview' ? 'overview' : 'workspace' })
  },
  setNodeFilter(ip: string | null): void {
    patch({ nodeFilter: ip })
  },
  setSearchQuery(q: string): void {
    patch({ searchQuery: q })
  },
  setHoveredBlockId(blockId: string | null): void {
    if (state.hoveredBlockId !== blockId) {
      patch({ hoveredBlockId: blockId })
    }
  },
  markSeen(sk: string): void {
    patch({ seenSeqs: { ...state.seenSeqs, [sk]: Date.now() } })
    persistLocalState()
  },
  sessionTitle(s: SessionBlock): string {
    return resolveSessionTitle(state.roster, s)
  },
  nodeLabel(ip: string): string {
    const activeProfile = state.profiles.find((p) => p.id === state.activeProfileId) ?? null
    return resolveFriendlyHostLabel({
      ipOrId: ip,
      roster: state.roster,
      hosts: state.model.hosts,
      serverStatus: state.model.serverStatus,
      activeProfile,
    })
  },

  async resetLocalCache(): Promise<void> {
    await idb.clearAll()
    koreWs.disconnect()
    patch({
      authenticated: false,
      v21Ready: false,
      model: createEmptyObjectModel(),
      profiles: [],
      activeProfileId: null,
      workspaces: [],
      activeWorkspaceId: null,
      savedProjects: [],
      seenSeqs: {},
      recentDirs: {},
    })
  },
}

export function useAppStore(): AppStoreSnapshot {
  return useSyncExternalStore(appStore.subscribe, appStore.getSnapshot, appStore.getSnapshot)
}
