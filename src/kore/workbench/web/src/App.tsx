import { useCallback, useEffect, useRef, useState } from 'react'
import { ExternalLink, LayoutGrid, PanelLeft, PanelRight, Search, Undo2, X } from 'lucide-react'
import { toast } from 'sonner'
import { SessionSidebar } from '@/components/shell/SessionSidebar'
import { ActivityModeDrawer } from '@/components/shell/ActivityModeDrawer'
import { BusyCloseDialog } from '@/components/shell/BusyCloseDialog'
import { FloatingPanesLayer } from '@/components/shell/FloatingPanesLayer'
import { HostManagerModal, type HostManagerTab } from '@/components/shell/HostManagerModal'
import {
  PathBrowserDialog,
  QuickLookModal,
  type QuickLookTarget,
} from '@/components/shell/PathBrowserDialog'
import { QuickTerminalOverlay } from '@/components/shell/QuickTerminalOverlay'
import { UiPromptModal } from '@/components/shell/UiPromptModal'
import { WhichKeyHud } from '@/components/shell/WhichKeyHud'
import { TabGroupStage } from '@/components/pane/TabGroupStage'
import { Overview, type OpenPayload } from '@/components/overview/Overview'
import { LaunchDialog } from '@/components/overview/LaunchDialog'
import { RenameDialog } from '@/components/overview/RenameDialog'
import { BrandMark } from '@/components/BrandMark'
import {
  CommandPalette,
  openCommandPalette,
  openGoToAnything,
} from '@/components/CommandPalette'
import { Hint } from '@/components/Hint'
import { ShortcutsDialog } from '@/components/ShortcutsDialog'
import { SettingsDialog } from '@/components/SettingsMenu'
import { useIsMobile } from '@/hooks/useIsMobile'
import { useVisualViewport } from '@/hooks/useVisualViewport'
import { activityStore, useActivityRosterObserver, type BusyCloseItem } from '@/lib/activity'
import {
  kUndoCloseRestore,
  kUndoCloseSoftClose,
  safeHttpUrl,
  type LayoutSyncPayload,
} from '@/lib/api'
import {
  findGroupInState,
  parseEntityOrSessionRef,
  registerClientActionOverride,
  registerClientActionRosterProvider,
  resolveActiveGroupTarget,
  resolveSessionFromRoster,
  resolveWorkspaceTarget,
  wireKwsClientActions,
} from '@/lib/client-actions'
import {
  formatChordForDisplay,
  formatCommandShortcut,
  keybindingsStore,
  RESIZE_KEY_MODE,
  useKeybindings,
} from '@/lib/keybindings'
import {
  buildNodes,
  effectiveSessionProvider,
  emptyLabels,
  nodeName as nodeNameOf,
  sessKey,
  sessName,
  sessionSupportsChatToggle,
} from '@/lib/kore'
import { paneStore, usePaneState } from '@/lib/pane/store'
import { RosterProvider, useRosterCtx } from '@/lib/roster-context'
import {
  clientRuntime,
  useClientRuntime,
  type OpenUrlNotice,
} from '@/lib/runtime/client-runtime'
import { effectiveState, seenStore, useSeenVersion } from '@/lib/seen'
import { getSessionPref, sessionPrefKey } from '@/lib/session-prefs'
import { kws } from '@/lib/term/kws'
import { undoableForSecsGet, useAutoTitleMode } from '@/lib/term/settings'
import { sendToFocusedTerminal } from '@/lib/term/terminal'
import { openLaunch, openSettings, setUi, useUi } from '@/lib/ui'
import { cn } from '@/lib/utils'

function isTerminalTarget(target: EventTarget | null): boolean {
  return target instanceof Element && Boolean(target.closest('.xterm'))
}

function isTextInputTarget(target: EventTarget | null): boolean {
  if (!(target instanceof Element)) return false
  // xterm renders an internal <textarea class="xterm-helper-textarea">; treat it as terminal, not a form input
  if (target.closest('.xterm')) return false
  if (
    target.closest(
      'input, textarea, select, [contenteditable=""], [contenteditable="true"]',
    )
  ) {
    return true
  }
  return target instanceof HTMLElement && target.isContentEditable
}

function hasOpenHigherOverlay(): boolean {
  if (typeof document === 'undefined') return false
  return Boolean(
    document.querySelector(
      '[role="dialog"][data-state="open"], [data-overlay-modal="true"]',
    ),
  )
}

function getFocusedTerminalWinId(): string | undefined {
  if (typeof window === 'undefined' || typeof document === 'undefined') return undefined
  const winLast = (
    window as unknown as { __koreLastFocusedTermWinId?: string }
  ).__koreLastFocusedTermWinId

  const activeEl = document.activeElement
  if (activeEl instanceof Element) {
    const qt = activeEl.closest('[data-quick-terminal="true"]')
    if (qt) {
      const qtWinId = qt.getAttribute('data-term-win-id')
      if (qtWinId) return qtWinId
      if (winLast && winLast.startsWith('quick-term-')) return winLast
    }
    const flt = activeEl.closest('[data-floating-pane]')
    if (flt) {
      const fltId = flt.getAttribute('data-floating-pane')
      if (fltId) return `flt-${fltId}`
    }
    if (activeEl.closest('.xterm') && winLast) {
      return winLast
    }
  }

  const openQt = document.querySelector('[data-quick-terminal="true"]')
  if (openQt) {
    const qtWinId = openQt.getAttribute('data-term-win-id')
    if (qtWinId) return qtWinId
    if (winLast && winLast.startsWith('quick-term-')) return winLast
  }

  if (winLast && winLast.startsWith('flt-')) {
    const fltId = winLast.slice(4)
    if (document.querySelector(`[data-floating-pane="${fltId}"]`)) {
      return winLast
    }
  }

  const focusedFlt = document.querySelector('[data-floating-pane][data-focused="true"]')
  if (focusedFlt) {
    const fltId = focusedFlt.getAttribute('data-floating-pane')
    if (fltId) return `flt-${fltId}`
  }

  const activeTab = paneStore.activeTab()
  if (activeTab?.kind === 'terminal') return activeTab.id
  return winLast || undefined
}

function restoreActiveTerminalFocus(): void {
  if (typeof window === 'undefined' || typeof document === 'undefined') return
  const tryFocus = () => {
    // Do not steal focus if any modal dialog or overlay drawer is still open
    if (hasOpenHigherOverlay()) return
    const active = document.activeElement
    const focusDropped =
      !active ||
      active === document.body ||
      active === document.documentElement ||
      !active.isConnected
    if (!focusDropped) return

    // 1. QuickTerminalOverlay if open
    const qtTextarea = document.querySelector<HTMLTextAreaElement>(
      '[data-quick-terminal="true"] .xterm-helper-textarea',
    )
    if (qtTextarea) {
      qtTextarea.focus({ preventScroll: true })
      return
    }

    // 2. Last focused FloatingPane if still mounted
    const winLast = (
      window as unknown as { __koreLastFocusedTermWinId?: string }
    ).__koreLastFocusedTermWinId
    if (winLast && winLast.startsWith('flt-')) {
      const fltTextarea = document.querySelector<HTMLTextAreaElement>(
        `[data-floating-pane="${winLast.slice(4)}"] .xterm-helper-textarea`,
      )
      if (fltTextarea) {
        fltTextarea.focus({ preventScroll: true })
        return
      }
    }
    const focusedFltTextarea = document.querySelector<HTMLTextAreaElement>(
      '[data-floating-pane][data-focused="true"] .xterm-helper-textarea',
    )
    if (focusedFltTextarea) {
      focusedFltTextarea.focus({ preventScroll: true })
      return
    }

    // 3. Active docked terminal pane in workbench mode
    const s = paneStore.get()
    if (s.mainMode !== 'workbench') return
    const activePaneTextarea = document.querySelector<HTMLTextAreaElement>(
      '[data-pane-card][data-active-pane] .xterm-helper-textarea',
    )
    if (activePaneTextarea) {
      activePaneTextarea.focus({ preventScroll: true })
      return
    }

    // 4. Fallback to active terminal tab inside <main>
    const activeTab = paneStore.activeTab()
    if (activeTab?.kind === 'terminal') {
      const mainTextarea = document.querySelector<HTMLTextAreaElement>(
        'main .xterm-helper-textarea',
      )
      mainTextarea?.focus({ preventScroll: true })
    }
  }

  requestAnimationFrame(() => {
    tryFocus()
    // Backup passes after Radix Dialog duration-150 close animation / inert cleanup finishes
    setTimeout(tryFocus, 70)
    setTimeout(tryFocus, 180)
  })
}

function Shell() {
  const pane = usePaneState()
  useKeybindings()
  const runtime = useClientRuntime()
  useSeenVersion()
  const autoTitleMode = useAutoTitleMode()
  const ui = useUi()
  const { roster, error, fetchedAt, refresh } = useRosterCtx()
  const mobile = useIsMobile()
  useVisualViewport()

  // Lock root viewport & disable rubber-band bounce on mobile while keeping desktop untouched
  useEffect(() => {
    const root = document.documentElement
    root.classList.toggle('kore-mobile-shell', mobile)
    return () => {
      root.classList.remove('kore-mobile-shell')
    }
  }, [mobile])

  const [mobileMenuOpen, setMobileMenuOpen] = useState(false)
  const [mobileHomeTab, setMobileHomeTabState] = useState<'projects' | 'overview'>(() => {
    try {
      return localStorage.getItem('kore.mobile.homeTab') === 'overview' ? 'overview' : 'projects'
    } catch {
      return 'projects'
    }
  })
  const setMobileHomeTab = (next: 'projects' | 'overview') => {
    setMobileHomeTabState(next)
    try {
      localStorage.setItem('kore.mobile.homeTab', next)
    } catch {
      /* ignore storage errors */
    }
  }

  // REX overlay states
  const [shortcutsOpen, setShortcutsOpen] = useState(false)
  const [activityOpen, setActivityOpen] = useState(false)
  const activityOpenRef = useRef(activityOpen)
  const [activityFilter, setActivityFilter] = useState<'all' | 'blocked' | 'done'>('all')
  const [quickTermOpen, setQuickTermOpen] = useState(false)
  const quickTermOpenRef = useRef(quickTermOpen)
  useEffect(() => {
    activityOpenRef.current = activityOpen
  }, [activityOpen])
  useEffect(() => {
    quickTermOpenRef.current = quickTermOpen
  }, [quickTermOpen])
  const [quickTermNodeIp, setQuickTermNodeIp] = useState<string | undefined>(undefined)
  const [pathBrowserOpen, setPathBrowserOpen] = useState(false)
  const [pathBrowserMode, setPathBrowserMode] = useState<'insert' | 'goto'>('insert')
  const [quickLookTarget, setQuickLookTarget] = useState<QuickLookTarget | null>(null)
  const [hostManagerOpen, setHostManagerOpen] = useState(false)
  const [hostManagerTab, setHostManagerTab] = useState<HostManagerTab>('hosts')
  const [busyCloseState, setBusyCloseState] = useState<
    | {
        kind: 'group'
        groupId: string
        title: string
        items: BusyCloseItem[]
      }
    | {
        kind: 'workspace'
        workspaceId: string
        title: string
        items: BusyCloseItem[]
      }
    | {
        kind: 'floating'
        floatingId: string
        title: string
        items: BusyCloseItem[]
      }
    | null
  >(null)
  const [altHeld, setAltHeld] = useState(false)
  const [hoverChromeOpen, setHoverChromeOpen] = useState(false)
  const [peekChrome, setPeekChrome] = useState(false)
  const [undoNowSec, setUndoNowSec] = useState(() => Math.floor(Date.now() / 1000))
  const hoverCloseTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null)
  const overlaySidebarRef = useRef<HTMLDivElement>(null)
  const prevHeaderVisRef = useRef<'always' | 'hover' | 'hidden' | null>(null)
  const [prevChromeState, setPrevChromeState] = useState({
    vis: pane.chromeVisibility,
    leftOpen: pane.leftOpen,
  })
  if (
    prevChromeState.vis !== pane.chromeVisibility ||
    prevChromeState.leftOpen !== pane.leftOpen
  ) {
    const wasOpen = prevChromeState.leftOpen
    setPrevChromeState({ vis: pane.chromeVisibility, leftOpen: pane.leftOpen })
    if (pane.chromeVisibility !== 'hover' && hoverChromeOpen) {
      setHoverChromeOpen(false)
    }
    if (pane.chromeVisibility === 'always' && pane.leftOpen && peekChrome) {
      setPeekChrome(false)
    }
    if (wasOpen && !pane.leftOpen) {
      if (peekChrome) setPeekChrome(false)
      if (hoverChromeOpen) setHoverChromeOpen(false)
    }
  }

  const [prevMobile, setPrevMobile] = useState(mobile)
  const rosterRef = useRef(roster)
  useEffect(() => {
    rosterRef.current = roster
  }, [roster])

  if (prevMobile !== mobile) {
    setPrevMobile(mobile)
    if (!mobile && mobileMenuOpen) setMobileMenuOpen(false)
  }

  useActivityRosterObserver(() => paneStore.visibleSessionKeys())

  // Convergent focus restoration: whenever ANY global overlay closes and focus falls to document.body,
  // restore keyboard focus to the active terminal (QuickTerminal / FloatingPane / active docked pane).
  const openOverlayCount =
    Number(shortcutsOpen) +
    Number(activityOpen) +
    Number(quickTermOpen) +
    Number(pathBrowserOpen) +
    Number(Boolean(quickLookTarget)) +
    Number(hostManagerOpen) +
    Number(Boolean(busyCloseState)) +
    Number(mobileMenuOpen) +
    Number(ui.settingsOpen) +
    Number(ui.launchOpen) +
    Number(Boolean(ui.rename)) +
    Number(runtime.uiPrompts.length > 0)
  const prevOverlayCountRef = useRef(openOverlayCount)
  useEffect(() => {
    const prev = prevOverlayCountRef.current
    prevOverlayCountRef.current = openOverlayCount
    if (openOverlayCount < prev) {
      restoreActiveTerminalFocus()
    }
  }, [openOverlayCount])

  useEffect(() => {
    const onRestore = () => restoreActiveTerminalFocus()
    window.addEventListener('kore:restore-terminal-focus', onRestore)
    return () => window.removeEventListener('kore:restore-terminal-focus', onRestore)
  }, [])

  // Escape closes Mobile Navigation Drawer when topmost
  useEffect(() => {
    if (!mobileMenuOpen) return
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== 'Escape' || e.metaKey || e.ctrlKey || e.altKey) return
      if (
        document.querySelector(
          '[role="dialog"][data-state="open"], [data-command-palette="true"]',
        )
      ) {
        return
      }
      e.preventDefault()
      e.stopPropagation()
      setMobileMenuOpen(false)
    }
    window.addEventListener('keydown', onKey, true)
    return () => window.removeEventListener('keydown', onKey, true)
  }, [mobileMenuOpen])

  const cancelHoverClose = useCallback(() => {
    if (hoverCloseTimerRef.current) {
      clearTimeout(hoverCloseTimerRef.current)
      hoverCloseTimerRef.current = null
    }
  }, [])

  const scheduleHoverClose = useCallback(
    (relatedTarget?: EventTarget | null) => {
      if (
        relatedTarget instanceof Element &&
        relatedTarget.closest(
          '[data-radix-popper-content-wrapper], [role="menu"], [role="listbox"], [role="dialog"]',
        )
      ) {
        return
      }
      cancelHoverClose()
      hoverCloseTimerRef.current = setTimeout(() => {
        hoverCloseTimerRef.current = null
        // Do not collapse hover chrome while a portaled Radix dropdown/menu/popover is open
        if (
          document.querySelector(
            '[data-radix-popper-content-wrapper], [role="menu"][data-state="open"], [role="listbox"][data-state="open"]',
          )
        ) {
          return
        }
        setHoverChromeOpen(false)
      }, 220)
    },
    [cancelHoverClose],
  )

  useEffect(() => {
    return () => cancelHoverClose()
  }, [cancelHoverClose])

  // Dismiss overlay hover/peek sidebar cleanly on outside pointerdown or Escape (when no modal is open)
  const pinnedChromeVisibleForEffect = pane.chromeVisibility === 'always' && pane.leftOpen
  const overlayChromeActive =
    !pinnedChromeVisibleForEffect &&
    (peekChrome || (pane.chromeVisibility === 'hover' && hoverChromeOpen))
  useEffect(() => {
    if (!overlayChromeActive) return
    const onPointerDown = (e: PointerEvent) => {
      const target = e.target as Element | null
      if (!target) return
      if (overlaySidebarRef.current?.contains(target)) return
      if (
        target.closest(
          '[data-radix-popper-content-wrapper], [role="menu"], [role="listbox"], [role="dialog"]',
        )
      ) {
        return
      }
      cancelHoverClose()
      setHoverChromeOpen(false)
      setPeekChrome(false)
    }
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== 'Escape' || e.metaKey || e.ctrlKey || e.altKey) return
      if (hasOpenHigherOverlay() || document.querySelector('[data-quick-terminal="true"]')) return
      if (peekChrome) {
        e.preventDefault()
        setPeekChrome(false)
        setHoverChromeOpen(false)
      }
    }
    window.addEventListener('pointerdown', onPointerDown, true)
    window.addEventListener('keydown', onKey)
    return () => {
      window.removeEventListener('pointerdown', onPointerDown, true)
      window.removeEventListener('keydown', onKey)
    }
  }, [overlayChromeActive, peekChrome, cancelHoverClose])

  // Sync density attribute on <html> for Comfortable vs Compact styling
  useEffect(() => {
    document.documentElement.dataset.density = pane.density
  }, [pane.density])

  // Auto-clear remote open_url pill after 30s (pure render without Date.now())
  useEffect(() => {
    if (!runtime.lastOpenUrl) return
    const timer = setTimeout(() => clientRuntime.clearLastOpenUrl(), 30_000)
    return () => clearTimeout(timer)
  }, [runtime.lastOpenUrl])

  // Countdown tick for Undo-Close floating banner (immediately sync undoNowSec when entries change)
  const latestRawUndo = runtime.undoableEntries[0] ?? null
  const effectiveUndoNowSec = Math.max(undoNowSec, latestRawUndo?.closed_at || 0)
  const activeUndoEntries = runtime.undoableEntries.filter((e) => e.expires_at > effectiveUndoNowSec)
  useEffect(() => {
    if (runtime.undoableEntries.length === 0) return
    const init = setTimeout(() => setUndoNowSec(Math.floor(Date.now() / 1000)), 0)
    const t = setInterval(() => setUndoNowSec(Math.floor(Date.now() / 1000)), 1000)
    return () => {
      clearTimeout(init)
      clearInterval(t)
    }
  }, [runtime.undoableEntries])

  // Jump helper for Activity Mode / Web Notifications / BusyCloseDialog
  const jumpToSessionKey = useCallback((sessionKey: string) => {
    const curRoster = rosterRef.current
    const slash = sessionKey.indexOf('/')
    if (slash <= 0) return
    const nodeIp = sessionKey.slice(0, slash)
    const name = sessionKey.slice(slash + 1)
    const prefix = curRoster?.prefix || 'kore-'
    const labels = curRoster?.labels || emptyLabels
    const nodes = buildNodes(curRoster?.nodes || [])
    const live = curRoster?.sessions?.find((s) => s.node_ip === nodeIp && s.name === name)
    activityStore.markRead(sessionKey)
    paneStore.setMainMode('workbench')
    paneStore.openSession({
      node_ip: nodeIp,
      name,
      writable: live ? live.writable : true,
      label: live ? sessName(live, labels, prefix) : name,
      node: nodeNameOf(nodeIp, nodes, labels),
      provider: live ? effectiveSessionProvider(live) : undefined,
      runtime: live?.runtime,
      chatCapable: live ? sessionSupportsChatToggle(live) : undefined,
      cwd: live?.live_cwd || live?.cwd,
      defaultKind: live?.default_view,
    })
  }, [])

  useEffect(() => {
    activityStore.setJumpHandler(jumpToSessionKey)
  }, [jumpToSessionKey])

  // Soft-close session tabs into server Undo-Close grace window and protect ephemeral PTYs from immediate `stop`
  const softCloseSessionTabs = useCallback(
    (tabs: Array<{ node_ip: string; name: string }>) => {
      const graceSecs = undoableForSecsGet()
      if (graceSecs <= 0 || tabs.length === 0) return
      const seen = new Set<string>()
      for (const tab of tabs) {
        const key = `${tab.node_ip}/${tab.name}`
        if (seen.has(key)) continue
        seen.add(key)
        paneStore.markUndoProtected(tab.node_ip, tab.name, graceSecs)
        const sentWs = kws.sendControl({
          t: 'undo_close',
          action: 'close',
          node_ip: tab.node_ip,
          name: tab.name,
          undoable_for_secs: graceSecs,
        })
        if (!sentWs) {
          void kUndoCloseSoftClose(tab.node_ip, tab.name, graceSecs)
            .then(() => clientRuntime.refreshUndoable())
            .catch(() => {})
        }
      }
    },
    [],
  )

  // Perform close group (with optional soft-close into server Undo-Close grace window)
  const executeCloseGroup = useCallback(
    (groupId: string) => {
      const s = paneStore.get()
      const g = s.groups[groupId]
      if (!g) return
      const sessionTabs: Array<{ node_ip: string; name: string }> = []
      for (const tid of g.tabIds) {
        const t = s.tabs[tid]
        if (t && (t.kind === 'terminal' || t.kind === 'chat')) {
          sessionTabs.push({ node_ip: t.node_ip, name: t.name })
        }
      }
      softCloseSessionTabs(sessionTabs)
      paneStore.closeGroup(groupId)
    },
    [softCloseSessionTabs],
  )

  const executeCloseWorkspace = useCallback(
    (workspaceId: string) => {
      const s = paneStore.get()
      const ws = s.workspaces[workspaceId]
      if (!ws) return
      const wsTabs = Object.values(
        workspaceId === s.activeWorkspaceId ? s.tabs : ws.layout.tabs,
      )
      const sessionTabs: Array<{ node_ip: string; name: string }> = []
      for (const t of wsTabs) {
        if (t && (t.kind === 'terminal' || t.kind === 'chat')) {
          sessionTabs.push({ node_ip: t.node_ip, name: t.name })
        }
      }
      softCloseSessionTabs(sessionTabs)
      paneStore.closeWorkspace(workspaceId)
    },
    [softCloseSessionTabs],
  )

  const requestCloseGroupWithGuard = useCallback(
    (groupId: string): 'closed' | 'pending_confirmation' | 'not_found' => {
      const s = paneStore.get()
      const g = s.groups[groupId]
      if (!g) return 'not_found'
      const targets: Array<{ node_ip: string; name: string; label?: string }> = []
      for (const tid of g.tabIds) {
        const t = s.tabs[tid]
        if (t && (t.kind === 'chat' || t.kind === 'terminal')) {
          targets.push({ node_ip: t.node_ip, name: t.name, label: t.label || t.name })
        }
      }
      const busyItems = activityStore.getBusyCloseItems(targets, rosterRef.current?.sessions || [])
      if (busyItems.length > 0) {
        setBusyCloseState({
          kind: 'group',
          groupId,
          title: '关闭包含活跃任务的窗格？',
          items: busyItems,
        })
        return 'pending_confirmation'
      }
      executeCloseGroup(groupId)
      return 'closed'
    },
    [executeCloseGroup],
  )

  const requestCloseWorkspaceWithGuard = useCallback(
    (workspaceId: string): 'closed' | 'pending_confirmation' | 'not_found' => {
      const s = paneStore.get()
      const ws = s.workspaces[workspaceId]
      if (!ws) return 'not_found'
      const wsTabs = Object.values(
        workspaceId === s.activeWorkspaceId ? s.tabs : ws.layout.tabs,
      )
      const targets: Array<{ node_ip: string; name: string; label?: string }> = []
      for (const t of wsTabs) {
        if (t && (t.kind === 'chat' || t.kind === 'terminal')) {
          targets.push({ node_ip: t.node_ip, name: t.name, label: t.label || t.name })
        }
      }
      const busyItems = activityStore.getBusyCloseItems(targets, rosterRef.current?.sessions || [])
      if (busyItems.length > 0) {
        setBusyCloseState({
          kind: 'workspace',
          workspaceId,
          title: '关闭包含活跃任务的工作区？',
          items: busyItems,
        })
        return 'pending_confirmation'
      }
      executeCloseWorkspace(workspaceId)
      return 'closed'
    },
    [executeCloseWorkspace],
  )

  // Register browser UI hooks into the unified WS v3 ClientActionRegistry on mount
  // (for `kore -C CLIENT do ...`) and cleanly unregister on unmount.
  useEffect(() => {
    wireKwsClientActions()

    const parseBool = (v: unknown): boolean | undefined => {
      if (typeof v === 'boolean') return v
      if (typeof v === 'string') {
        const low = v.trim().toLowerCase()
        if (low === 'true' || low === '1' || low === 'on' || low === 'yes') return true
        if (low === 'false' || low === '0' || low === 'off' || low === 'no') return false
      }
      return undefined
    }

    const unsubs: Array<() => void> = [
      registerClientActionRosterProvider(() => rosterRef.current),

      registerClientActionOverride('chrome.toggle_sidebar', (args) => {
        const s = paneStore.get()
        const explicit = parseBool(args.open)
        setPeekChrome(false)
        setHoverChromeOpen(false)
        if (explicit !== undefined) {
          if (explicit && s.mainMode === 'overview') paneStore.setMainMode('workbench')
          paneStore.setLeftOpen(explicit)
        } else if (s.mainMode === 'overview') {
          paneStore.setMainMode('workbench')
          paneStore.setLeftOpen(true)
        } else {
          paneStore.toggleLeft()
        }
        const next = paneStore.get()
        return { ok: true, result: { left_open: next.leftOpen, main_mode: next.mainMode } }
      }),

      registerClientActionOverride('activity.toggle', (args) => {
        const rawFilter = typeof args.filter === 'string' ? args.filter.trim().toLowerCase() : ''
        const filter =
          rawFilter === 'blocked' || rawFilter === 'done' || rawFilter === 'all'
            ? rawFilter
            : undefined
        if (filter) setActivityFilter(filter)
        const explicit = parseBool(args.open)
        const nextOpen = explicit !== undefined ? explicit : filter ? true : !activityOpenRef.current
        activityOpenRef.current = nextOpen
        setActivityOpen(nextOpen)
        return { ok: true, result: { open: nextOpen, filter: filter || null } }
      }),

      registerClientActionOverride('palette.open', (args) => {
        const mode = typeof args.mode === 'string' && args.mode.trim().toLowerCase() === 'go' ? 'go' : 'all'
        if (mode === 'go') openGoToAnything()
        else openCommandPalette('all')
        return { ok: true, result: { mode } }
      }),

      registerClientActionOverride('quick_terminal.toggle', (args) => {
        const nodeIp =
          (typeof args.node_ip === 'string' && args.node_ip.trim()) ||
          (typeof args.nodeIp === 'string' && args.nodeIp.trim()) ||
          undefined
        if (nodeIp) setQuickTermNodeIp(nodeIp)
        const explicit = parseBool(args.open)
        const nextOpen = explicit !== undefined ? explicit : !quickTermOpenRef.current
        quickTermOpenRef.current = nextOpen
        setQuickTermOpen(nextOpen)
        return { ok: true, result: { open: nextOpen, node_ip: nodeIp || null } }
      }),

      registerClientActionOverride('session.select', (args, meta) => {
        const curRoster = rosterRef.current
        const prefix = curRoster?.prefix || 'kore-'
        const labels = curRoster?.labels || emptyLabels
        const nodes = buildNodes(curRoster?.nodes || [])

        const reqSessionId =
          (typeof args.session_id === 'string' && args.session_id.trim()) ||
          (typeof args.sessionId === 'string' && args.sessionId.trim()) ||
          ''
        const reqSessionKey =
          (typeof args.session_key === 'string' && args.session_key.trim()) ||
          (typeof args.sessionKey === 'string' && args.sessionKey.trim()) ||
          meta.session_key ||
          ''
        const reqSession = typeof args.session === 'string' ? args.session.trim() : ''
        const reqBlockId =
          (typeof args.block_id === 'string' && args.block_id.trim()) ||
          (typeof args.blockId === 'string' && args.blockId.trim()) ||
          meta.block_id ||
          ''
        const reqName = typeof args.name === 'string' ? args.name.trim() : ''
        const reqNodeIp =
          (typeof args.node_ip === 'string' && args.node_ip.trim()) ||
          (typeof args.nodeIp === 'string' && args.nodeIp.trim()) ||
          ''
        const reqKind =
          args.kind === 'chat' || args.kind === 'terminal' ? args.kind : undefined

        const live = resolveSessionFromRoster(
          {
            sessionId: reqSessionId || undefined,
            sessionKey: reqSessionKey || undefined,
            session: reqSession || undefined,
            blockId: reqBlockId || undefined,
            name: reqName || undefined,
            nodeIp: reqNodeIp || undefined,
          },
          curRoster,
        )

        if (live) {
          const sk = `${live.node_ip}/${live.name}`
          activityStore.markRead(sk)
          paneStore.setMainMode('workbench')
          paneStore.openSession({
            node_ip: live.node_ip,
            name: live.name,
            writable: live.writable,
            label: labels.sessions?.[sk]?.name || sessName(live, labels, prefix),
            node: nodeNameOf(live.node_ip, nodes, labels),
            provider: effectiveSessionProvider(live),
            runtime: live.runtime,
            chatCapable: sessionSupportsChatToggle(live),
            cwd: live.live_cwd || live.cwd,
            kind: reqKind,
            defaultKind: live.default_view,
          })
          const next = paneStore.get()
          return {
            ok: true,
            result: {
              session_key: sk,
              active_workspace_id: next.activeWorkspaceId,
              focused_group_id: next.focusedGroupId,
            },
          }
        }

        const s = paneStore.get()
        const hit = findGroupInState(s, {
          sessionId: reqSessionId || undefined,
          sessionKey: reqSessionKey || undefined,
          session: reqSession || undefined,
          blockId: reqBlockId || undefined,
          name: reqName || undefined,
          nodeIp: reqNodeIp || undefined,
          allowCrossWorkspace: true,
        })
        if (hit) {
          paneStore.setMainMode('workbench')
          if (hit.workspaceId !== s.activeWorkspaceId) paneStore.activateWorkspace(hit.workspaceId)
          paneStore.focusGroup(hit.groupId)
          const next = paneStore.get()
          const focusedGroup = next.groups[next.focusedGroupId]
          const activeTab = focusedGroup?.activeTabId ? next.tabs[focusedGroup.activeTabId] : null
          const sk =
            activeTab && (activeTab.kind === 'chat' || activeTab.kind === 'terminal')
              ? `${activeTab.node_ip}/${activeTab.name}`
              : reqSessionKey || undefined
          if (sk) activityStore.markRead(sk)
          return {
            ok: true,
            result: {
              ...(sk ? { session_key: sk } : {}),
              active_workspace_id: next.activeWorkspaceId,
              focused_group_id: next.focusedGroupId,
            },
          }
        }

        for (const rawRef of [reqSessionKey, reqSessionId, reqSession, reqBlockId]) {
          const parsed = parseEntityOrSessionRef(rawRef, prefix)
          if (parsed) {
            jumpToSessionKey(parsed.sessionKey)
            const next = paneStore.get()
            return {
              ok: true,
              result: {
                session_key: parsed.sessionKey,
                active_workspace_id: next.activeWorkspaceId,
                focused_group_id: next.focusedGroupId,
              },
            }
          }
        }

        const fallbackName =
          reqName ||
          (reqSession && !reqSession.includes('/') && !reqSession.includes(':') ? reqSession : '') ||
          (reqSessionId && !reqSessionId.includes('/') && !reqSessionId.includes(':')
            ? reqSessionId
            : '')
        if (reqNodeIp && fallbackName) {
          const sk = `${reqNodeIp}/${fallbackName}`
          jumpToSessionKey(sk)
          const next = paneStore.get()
          return {
            ok: true,
            result: {
              session_key: sk,
              active_workspace_id: next.activeWorkspaceId,
              focused_group_id: next.focusedGroupId,
            },
          }
        }

        return {
          ok: false,
          error:
            'Session not found (pass session_id, session_key, session, block_id, or name)',
        }
      }),

      registerClientActionOverride('pane.close', (args, meta) => {
        const s = paneStore.get()
        const gid = resolveActiveGroupTarget(args, meta, true)
        if (!gid || !s.groups[gid]) return { ok: false, error: 'Target pane not found' }
        if (parseBool(args.guard) === true && parseBool(args.force) !== true) {
          const outcome = requestCloseGroupWithGuard(gid)
          const next = paneStore.get()
          if (outcome === 'pending_confirmation') {
            return {
              ok: true,
              result: {
                pending_confirmation: true,
                group_id: gid,
                active_workspace_id: next.activeWorkspaceId,
                focused_group_id: next.focusedGroupId,
              },
            }
          }
        } else {
          executeCloseGroup(gid)
        }
        const next = paneStore.get()
        return {
          ok: true,
          result: {
            closed_group_id: gid,
            active_workspace_id: next.activeWorkspaceId,
            focused_group_id: next.focusedGroupId,
          },
        }
      }),

      registerClientActionOverride('window.close', (args) => {
        const s = paneStore.get()
        const ws = resolveWorkspaceTarget(s, args)
        if (!ws) return { ok: false, error: 'workspace not found' }
        if (parseBool(args.guard) === true && parseBool(args.force) !== true) {
          const outcome = requestCloseWorkspaceWithGuard(ws.id)
          const next = paneStore.get()
          if (outcome === 'pending_confirmation') {
            return {
              ok: true,
              result: {
                pending_confirmation: true,
                workspace_id: ws.id,
                active_workspace_id: next.activeWorkspaceId,
                focused_group_id: next.focusedGroupId,
              },
            }
          }
        } else {
          executeCloseWorkspace(ws.id)
        }
        const next = paneStore.get()
        return {
          ok: true,
          result: {
            closed_workspace_id: ws.id,
            active_workspace_id: next.activeWorkspaceId,
            focused_group_id: next.focusedGroupId,
          },
        }
      }),
    ]

    if (kws.connected()) {
      kws.announceClientCaps()
    }

    return () => {
      for (const fn of unsubs) fn()
    }
  }, [
    executeCloseGroup,
    executeCloseWorkspace,
    jumpToSessionKey,
    requestCloseGroupWithGuard,
    requestCloseWorkspaceWithGuard,
  ])

  const executeCloseFloating = useCallback(
    (floatingId: string) => {
      const s = paneStore.get()
      const flt = s.floatingPanes.find((p) => p.id === floatingId)
      if (!flt) return
      if (flt.tab.kind === 'terminal' || flt.tab.kind === 'chat') {
        softCloseSessionTabs([{ node_ip: flt.tab.node_ip, name: flt.tab.name }])
      }
      paneStore.closeFloatingPane(floatingId)
      window.dispatchEvent(new CustomEvent('kore:restore-terminal-focus'))
    },
    [softCloseSessionTabs],
  )

  const requestCloseFloatingWithGuard = useCallback(
    (floatingId: string) => {
      const s = paneStore.get()
      const flt = s.floatingPanes.find((p) => p.id === floatingId)
      if (!flt) return
      if (flt.tab.kind === 'chat' || flt.tab.kind === 'terminal') {
        const busyItems = activityStore.getBusyCloseItems(
          [{ node_ip: flt.tab.node_ip, name: flt.tab.name, label: flt.tab.label || flt.tab.name }],
          rosterRef.current?.sessions || [],
        )
        if (busyItems.length > 0) {
          setBusyCloseState({
            kind: 'floating',
            floatingId,
            title: '关闭包含活跃任务的悬浮窗？',
            items: busyItems,
          })
          return
        }
      }
      executeCloseFloating(floatingId)
    },
    [executeCloseFloating],
  )

  const restoreLatestUndoable = useCallback(
    async (undoId?: string) => {
      const entries = clientRuntime.getSnapshot().undoableEntries
      const target = undoId ? entries.find((e) => e.undo_id === undoId) : entries[0]
      if (!target) {
        toast('没有可撤销关闭的会话')
        return
      }
      try {
        const sentWs = kws.sendControl({
          t: 'undo_close',
          action: 'restore',
          undo_id: target.undo_id,
        })
        if (!sentWs) {
          await kUndoCloseRestore(target.undo_id)
        }
        paneStore.clearUndoProtected(target.node_ip, target.name)
        toast.success('已恢复关闭的活进程会话', {
          description: target.label || target.name,
        })
        paneStore.setMainMode('workbench')
        paneStore.openSession({
          node_ip: target.node_ip,
          name: target.name,
          writable: true,
          label: target.label || target.name,
          provider: target.provider,
          cwd: target.cwd,
        })
        setTimeout(() => restoreActiveTerminalFocus(), 100)
        setTimeout(() => {
          refresh()
          void clientRuntime.refreshUndoable()
        }, 400)
      } catch (e) {
        toast.error('恢复失败', { description: (e as Error).message })
      }
    },
    [refresh],
  )

  // Quick Look trigger (⌘Y): preview selected file, browser URL, or highlighted terminal/DOM path/URL
  const triggerQuickLook = useCallback(() => {
    const termSel =
      typeof window !== 'undefined'
        ? (
            window as unknown as { __koreGetTermSelection?: () => string }
          ).__koreGetTermSelection?.()?.trim() || ''
        : ''
    const domSel =
      typeof window !== 'undefined' ? window.getSelection()?.toString().trim() || '' : ''
    const sel = termSel || domSel
    const safeSelUrl = safeHttpUrl(sel)
    if (safeSelUrl) {
      setQuickLookTarget({ kind: 'url', url: safeSelUrl })
      return
    }
    const activeTab = paneStore.activeTab()
    if (sel && sel.startsWith('/') && activeTab && 'node_ip' in activeTab) {
      setQuickLookTarget({ kind: 'file', nodeIp: activeTab.node_ip, path: sel })
      return
    }
    if (activeTab?.kind === 'files' && activeTab.selectedFile) {
      setQuickLookTarget({
        kind: 'file',
        nodeIp: activeTab.node_ip,
        path: activeTab.selectedFile,
      })
      return
    }
    if (activeTab?.kind === 'browser' && activeTab.url) {
      const safeTabUrl = safeHttpUrl(activeTab.url)
      if (safeTabUrl) {
        setQuickLookTarget({ kind: 'url', url: safeTabUrl })
        return
      }
    }
    // Fallback: open Path Browser so user can pick a file to Quick Look
    setPathBrowserMode('insert')
    setPathBrowserOpen(true)
  }, [])

  // Cross-component CustomEvent listeners (layout_sync, activity, quick-terminal, undo-close, open-url, close-guard)
  useEffect(() => {
    const onLayoutSync = (e: Event) => {
      const detail = (
        e as CustomEvent<{
          payload?: LayoutSyncPayload
          revision?: number
          originClientId?: string
        }>
      ).detail
      paneStore.applyRemoteLayoutSync(
        detail?.payload,
        detail?.revision || 0,
        detail?.originClientId,
      )
    }
    const onActivityOpen = (e: Event) => {
      const detail = (e as CustomEvent<{ filter?: 'all' | 'blocked' | 'done' }>).detail
      if (detail?.filter) setActivityFilter(detail.filter)
      setActivityOpen((v) => (detail?.filter ? true : !v))
    }
    const onQuickTermToggle = (e: Event) => {
      const detail = (e as CustomEvent<{ nodeIp?: string }>).detail
      if (detail?.nodeIp) setQuickTermNodeIp(detail.nodeIp)
      setQuickTermOpen((v) => !v)
    }
    const onPathBrowserOpen = (e: Event) => {
      const detail = (e as CustomEvent<{ mode?: 'insert' | 'goto' }>).detail
      setPathBrowserMode(detail?.mode === 'goto' ? 'goto' : 'insert')
      setPathBrowserOpen(true)
    }
    const onHostManagerOpen = (e: Event) => {
      const detail = (e as CustomEvent<{ tab?: HostManagerTab }>).detail
      setHostManagerTab(detail?.tab || 'hosts')
      setHostManagerOpen(true)
    }
    const onUndoClose = (e: Event) => {
      const detail = (e as CustomEvent<{ undoId?: string }>).detail
      void restoreLatestUndoable(detail?.undoId)
    }
    const onRequestCloseGroup = (e: Event) => {
      const detail = (e as CustomEvent<{ groupId?: string }>).detail
      if (detail?.groupId) requestCloseGroupWithGuard(detail.groupId)
    }
    const onRequestCloseWorkspace = (e: Event) => {
      const detail = (e as CustomEvent<{ workspaceId?: string }>).detail
      if (detail?.workspaceId) requestCloseWorkspaceWithGuard(detail.workspaceId)
    }
    const onRequestCloseFloating = (e: Event) => {
      const detail = (e as CustomEvent<{ floatingId?: string }>).detail
      if (detail?.floatingId) requestCloseFloatingWithGuard(detail.floatingId)
    }
    const onJumpSession = (e: Event) => {
      const detail = (e as CustomEvent<{ sessionKey?: string }>).detail
      if (detail?.sessionKey) jumpToSessionKey(detail.sessionKey)
    }
    const onOpenUrl = (e: Event) => {
      const detail = (e as CustomEvent<OpenUrlNotice>).detail
      const safeUrl = safeHttpUrl(detail?.url)
      if (!safeUrl) return
      toast('远端程序请求打开链接 (kore-open)', {
        description: safeUrl,
        action: {
          label: '打开',
          onClick: () => window.open(safeUrl, '_blank', 'noopener,noreferrer'),
        },
        duration: 12_000,
      })
    }
    const onOpenShortcuts = () => setShortcutsOpen(true)

    window.addEventListener('kore:layout-sync-received', onLayoutSync)
    window.addEventListener('kore:activity-open', onActivityOpen)
    window.addEventListener('kore:quick-terminal-toggle', onQuickTermToggle)
    window.addEventListener('kore:open-path-browser', onPathBrowserOpen)
    window.addEventListener('kore:open-host-manager', onHostManagerOpen)
    window.addEventListener('kore:undo-close-trigger', onUndoClose)
    window.addEventListener('kore:request-close-group', onRequestCloseGroup)
    window.addEventListener('kore:request-close-workspace', onRequestCloseWorkspace)
    window.addEventListener('kore:request-close-floating', onRequestCloseFloating)
    window.addEventListener('kore:jump-to-session', onJumpSession)
    window.addEventListener('kore:open-url', onOpenUrl)
    window.addEventListener('kore:open-shortcuts-dialog', onOpenShortcuts)
    return () => {
      window.removeEventListener('kore:layout-sync-received', onLayoutSync)
      window.removeEventListener('kore:activity-open', onActivityOpen)
      window.removeEventListener('kore:quick-terminal-toggle', onQuickTermToggle)
      window.removeEventListener('kore:open-path-browser', onPathBrowserOpen)
      window.removeEventListener('kore:open-host-manager', onHostManagerOpen)
      window.removeEventListener('kore:undo-close-trigger', onUndoClose)
      window.removeEventListener('kore:request-close-group', onRequestCloseGroup)
      window.removeEventListener('kore:request-close-workspace', onRequestCloseWorkspace)
      window.removeEventListener('kore:request-close-floating', onRequestCloseFloating)
      window.removeEventListener('kore:jump-to-session', onJumpSession)
      window.removeEventListener('kore:open-url', onOpenUrl)
      window.removeEventListener('kore:open-shortcuts-dialog', onOpenShortcuts)
    }
  }, [
    jumpToSessionKey,
    requestCloseFloatingWithGuard,
    requestCloseGroupWithGuard,
    requestCloseWorkspaceWithGuard,
    restoreLatestUndoable,
  ])

  // Alt-hold workspace number keycaps (1..9) detector
  useEffect(() => {
    const onDown = (e: KeyboardEvent) => {
      if (e.key === 'Alt' && !e.metaKey && !e.ctrlKey) setAltHeld(true)
    }
    const onUp = (e: KeyboardEvent) => {
      if (e.key === 'Alt') setAltHeld(false)
    }
    const onBlur = () => setAltHeld(false)
    window.addEventListener('keydown', onDown)
    window.addEventListener('keyup', onUp)
    window.addEventListener('blur', onBlur)
    return () => {
      window.removeEventListener('keydown', onDown)
      window.removeEventListener('keyup', onUp)
      window.removeEventListener('blur', onBlur)
    }
  }, [])

  // Unified REX 3-layer Keybinding Engine + Alt+1..9 + bare `?`
  useEffect(() => {
    const executeCommand = (commandId: string) => {
      const s = paneStore.get()
      const gid = paneStore.activeGroupId()
      const activeTab = paneStore.activeTab()

      switch (commandId) {
        case 'palette.open':
        case 'palette.commands':
          openCommandPalette('all')
          return
        case 'palette.go_to_anything':
          openGoToAnything()
          return
        case 'activity.toggle':
        case 'leader.activity':
          setActivityOpen((v) => !v)
          return
        case 'shortcuts.toggle':
          setShortcutsOpen((v) => !v)
          return
        case 'path.insert':
          setPathBrowserMode('insert')
          setPathBrowserOpen(true)
          return
        case 'path.goto':
          setPathBrowserMode('goto')
          setPathBrowserOpen(true)
          return
        case 'quicklook.open':
          triggerQuickLook()
          return
        case 'chrome.toggle_sidebar':
          setPeekChrome(false)
          setHoverChromeOpen(false)
          if (s.mainMode === 'overview') {
            paneStore.setMainMode('workbench')
            paneStore.setLeftOpen(true)
          } else {
            paneStore.toggleLeft()
          }
          return
        case 'chrome.cycle_dock': {
          const next = paneStore.cycleDockPosition()
          toast(`工作区栏已停靠至：${next.toUpperCase()}`)
          return
        }
        case 'chrome.peek':
          setPeekChrome((v) => !v)
          return
        case 'chrome.peek_header':
          if (s.paneHeaderVisibility !== 'always') {
            prevHeaderVisRef.current = s.paneHeaderVisibility
            paneStore.setPaneHeaderVisibility('always')
          } else {
            const restoreVis = prevHeaderVisRef.current || 'hidden'
            prevHeaderVisRef.current = null
            paneStore.setPaneHeaderVisibility(restoreVis)
          }
          return
        case 'quick_terminal.toggle':
          setQuickTermOpen((v) => !v)
          return
        case 'hosts.open':
          setHostManagerTab('hosts')
          setHostManagerOpen(true)
          return
        case 'pane.split.right':
        case 'leader.new_split_right':
          paneStore.splitGroup(gid, 'row')
          return
        case 'pane.split.down':
        case 'leader.new_split_down':
          paneStore.splitGroup(gid, 'col')
          return
        case 'pane.split.auto':
          paneStore.splitAuto(gid)
          return
        case 'pane.zoom':
        case 'leader.zoom':
          paneStore.toggleZoom(gid)
          return
        case 'pane.focus.left':
          paneStore.focusDirection('left')
          return
        case 'pane.focus.right':
          paneStore.focusDirection('right')
          return
        case 'pane.focus.up':
          paneStore.focusDirection('up')
          return
        case 'pane.focus.down':
          paneStore.focusDirection('down')
          return
        case 'pane.resize.left':
          paneStore.resizeFocusedSplit('left')
          return
        case 'pane.resize.right':
          paneStore.resizeFocusedSplit('right')
          return
        case 'pane.resize.up':
          paneStore.resizeFocusedSplit('up')
          return
        case 'pane.resize.down':
          paneStore.resizeFocusedSplit('down')
          return
        case 'pane.balance':
          paneStore.balanceSplits()
          toast('已均分窗格比例')
          return
        case 'mode.resize':
          keybindingsStore.pushMode(RESIZE_KEY_MODE)
          return
        case 'pane.float':
        case 'leader.float':
          paneStore.floatGroup(gid)
          return
        case 'pane.float.minimize':
          paneStore.toggleMinimizeFloatingPane()
          return
        case 'pane.close':
        case 'leader.close':
          if (s.mainMode === 'workbench') {
            requestCloseGroupWithGuard(gid)
          }
          return
        case 'pane.undo_close':
          void restoreLatestUndoable()
          return
        case 'nav.back':
          paneStore.navigateBack()
          return
        case 'nav.forward':
          paneStore.navigateForward()
          return
        case 'workspace.prev':
        case 'workspace.next':
          if (s.mainMode === 'workbench' && s.workspaceOrder.length > 1) {
            const curIdx = s.workspaceOrder.indexOf(s.activeWorkspaceId)
            const baseIdx = curIdx >= 0 ? curIdx : 0
            const nextIdx =
              (baseIdx + (commandId === 'workspace.prev' ? -1 : 1) + s.workspaceOrder.length) %
              s.workspaceOrder.length
            paneStore.activateWorkspace(s.workspaceOrder[nextIdx])
          }
          return
        case 'session.toggle_mode':
          if (s.mainMode === 'workbench' && activeTab && (activeTab.kind === 'chat' || activeTab.kind === 'terminal')) {
            const liveSess = rosterRef.current?.sessions?.find(
              (x) => x.node_ip === activeTab.node_ip && x.name === activeTab.name,
            )
            const runtimeKind = liveSess?.runtime || activeTab.runtime
            const provider = liveSess ? effectiveSessionProvider(liveSess) : activeTab.provider
            if (runtimeKind !== 'structured' && sessionSupportsChatToggle(liveSess, provider)) {
              paneStore.setTabMode(activeTab.id, activeTab.kind === 'chat' ? 'terminal' : 'chat')
            }
          }
          return
        case 'session.mark_unread':
          if (activeTab && (activeTab.kind === 'chat' || activeTab.kind === 'terminal')) {
            const sk = `${activeTab.node_ip}/${activeTab.name}`
            const unread = activityStore.toggleUnread(sk)
            toast(unread ? '已标记为未读' : '已取消未读标记', { description: activeTab.label || activeTab.name })
          }
          return
        case 'term.find': {
          const winId = getFocusedTerminalWinId()
          if (winId) {
            window.dispatchEvent(
              new CustomEvent('kore:term-search-open', { detail: { winId } }),
            )
          }
          return
        }
        case 'term.copy_mode': {
          const winId = getFocusedTerminalWinId()
          if (winId) {
            window.dispatchEvent(
              new CustomEvent('kore:term-copy-mode-toggle', { detail: { winId } }),
            )
          }
          return
        }
        case 'leader.new_session':
          openLaunch('new')
          return
      }
    }

    const onKey = (e: KeyboardEvent) => {
      if (e.isComposing) return
      const inTextInput = isTextInputTarget(e.target)
      const inTerminal = isTerminalTarget(e.target)

      // Alt+1..9 quick workspace switch (safe everywhere)
      if (e.altKey && !e.metaKey && !e.ctrlKey && !e.shiftKey) {
        const digitMatch = /^Digit([1-9])$/.exec(e.code)
        const digit = digitMatch
          ? Number.parseInt(digitMatch[1], 10)
          : /^[1-9]$/.test(e.key)
            ? Number.parseInt(e.key, 10)
            : 0
        if (digit >= 1 && digit <= 9) {
          const s = paneStore.get()
          const targetWsId = s.workspaceOrder[digit - 1]
          if (targetWsId && s.workspaces[targetWsId]) {
            e.preventDefault()
            paneStore.activateWorkspace(targetWsId)
          }
          return
        }
      }

      // Bare `?` opens shortcuts cheatsheet outside inputs/xterm
      if (!e.metaKey && !e.ctrlKey && !e.altKey && e.key === '?' && !inTextInput && !inTerminal) {
        e.preventDefault()
        setShortcutsOpen((v) => !v)
        return
      }

      const res = keybindingsStore.matchKeyEvent(e, inTextInput)
      if (!res.matched) return

      // Special guard for `term.find` (⌘F): intercept when a terminal (QuickTerminal, FloatingPane,
      // or active docked terminal tab) is focused/active; let ChatView handle its own ⌘F otherwise.
      if (res.commandId === 'term.find') {
        const winId = getFocusedTerminalWinId()
        const activeTab = paneStore.activeTab()
        const hasTermTarget =
          inTerminal ||
          Boolean(document.querySelector('[data-quick-terminal="true"]')) ||
          Boolean(
            winId &&
              winId.startsWith('flt-') &&
              document.querySelector(`[data-floating-pane="${winId.slice(4)}"][data-focused="true"]`),
          ) ||
          activeTab?.kind === 'terminal'
        if (!winId || !hasTermTarget) return
      }

      e.preventDefault()
      e.stopPropagation()
      if (res.passthroughChord && inTerminal) {
        const ctrlMatch = /^ctrl\+([a-z])$/.exec(res.passthroughChord)
        if (ctrlMatch) {
          sendToFocusedTerminal(String.fromCharCode(ctrlMatch[1].charCodeAt(0) - 96))
        }
        return
      }
      if (res.commandId) {
        executeCommand(res.commandId)
      }
    }

    document.addEventListener('keydown', onKey)
    return () => document.removeEventListener('keydown', onKey)
  }, [requestCloseGroupWithGuard, restoreLatestUndoable, triggerQuickLook])

  // Sync live cluster roster into workspaces (re-runs when autoTitleMode changes)
  useEffect(() => {
    void autoTitleMode
    if (!roster || roster.ok === false) return
    const prefix = roster.prefix || 'kore-'
    const labels = roster.labels || emptyLabels
    const nodes = buildNodes(roster.nodes || [])
    const reachable = new Set((roster.nodes || []).map((n) => n.node_ip))
    paneStore.syncRoster(roster.sessions || [], reachable, labels, prefix, nodes)
  }, [roster, autoTitleMode])

  // Deep link `?session=<node_ip>/<name>`
  const deepLinkHandledRef = useRef(false)
  useEffect(() => {
    if (deepLinkHandledRef.current || !roster || roster.ok === false) return
    const qs = new URLSearchParams(location.search)
    const target = (qs.get('session') || '').trim()
    if (!target) {
      deepLinkHandledRef.current = true
      return
    }
    const prefix = roster.prefix || 'kore-'
    const labels = roster.labels || emptyLabels
    const nodes = buildNodes(roster.nodes || [])
    const hit = (roster.sessions || []).find(
      (s) => `${s.node_ip}/${s.name}` === target || s.name === target,
    )
    if (!hit) return
    deepLinkHandledRef.current = true
    paneStore.setMainMode('workbench')
    const hitPrefKey = sessionPrefKey(hit.node_ip, hit.name)
    const hitEffProv = effectiveSessionProvider(hit)
    const hitChatCapable = sessionSupportsChatToggle(hit)
    const hitChatFirstMobile =
      mobile &&
      hitChatCapable &&
      !getSessionPref(hitPrefKey).view &&
      Boolean(
        hit.chat_capable ||
          hit.bound_session_id ||
          hit.has_transcript ||
          (hit.detected_provider && hit.detected_provider !== 'shell'),
      )
    paneStore.openSession({
      node_ip: hit.node_ip,
      name: hit.name,
      writable: hit.writable,
      label: labels.sessions[sessKey(hit)]?.name || sessName(hit, labels, prefix),
      node: nodeNameOf(hit.node_ip, nodes, labels),
      provider: hitEffProv,
      runtime: hit.runtime,
      chatCapable: hitChatCapable,
      cwd: hit.live_cwd || hit.cwd,
      kind: hit.runtime === 'structured' || hitChatFirstMobile ? 'chat' : undefined,
      defaultKind: hit.default_view,
    })
    qs.delete('session')
    const nextUrl = location.pathname + (qs.toString() ? `?${qs.toString()}` : '') + location.hash
    history.replaceState(null, '', nextUrl)
  }, [roster, mobile])

  // Clear one-shot "done" reminder for visible sessions
  useEffect(() => {
    if (!roster || roster.ok === false) return
    const vis = paneStore.visibleSessionKeys()
    if (!vis.size) return
    for (const s of roster.sessions || []) {
      if (vis.has(sessKey(s))) seenStore.markSeen(sessKey(s), s.state_since)
    }
  }, [roster, pane])

  const openSession = (p: OpenPayload) => {
    paneStore.setMainMode('workbench')
    const prefKey = sessionPrefKey(p.session.node_ip, p.session.name)
    const effProv = effectiveSessionProvider(p.session)
    const chatCapable = sessionSupportsChatToggle(p.session)
    const chatFirstMobile =
      mobile &&
      chatCapable &&
      !getSessionPref(prefKey).view &&
      Boolean(
        p.session.chat_capable ||
          p.session.bound_session_id ||
          p.session.has_transcript ||
          (p.session.detected_provider && p.session.detected_provider !== 'shell'),
      )
    paneStore.openSession({
      node_ip: p.session.node_ip,
      name: p.session.name,
      writable: p.session.writable,
      label:
        p.labels.sessions[p.session.node_ip + '/' + p.session.name]?.name ||
        sessName(p.session, p.labels, p.prefix),
      node: nodeNameOf(p.session.node_ip, p.nodes, p.labels),
      provider: effProv,
      runtime: p.session.runtime,
      chatCapable,
      cwd: p.session.live_cwd || p.session.cwd,
      kind: p.session.runtime === 'structured' || chatFirstMobile ? 'chat' : undefined,
      defaultKind: p.session.default_view,
    })
  }

  const visible = paneStore.visibleSessionKeys()
  const sessions = roster?.sessions || []
  const needsYou = sessions.some((s) => effectiveState(s, visible, fetchedAt) === 'waiting')
  const doneSomewhere = !needsYou && sessions.some((s) => effectiveState(s, visible, fetchedAt) === 'done')
  const version = roster?.version || ''
  const versionLabel = version ? (version.startsWith('v') ? version : `v${version}`) : '状态'
  const hasDegradedNodes = Boolean(
    roster?.stale || (roster?.unreachable_nodes && roster.unreachable_nodes.length > 0),
  )
  const healthDotCls = error
    ? 'bg-[var(--bad)]'
    : hasDegradedNodes
      ? 'bg-[var(--warn)]'
      : ''
  const healthHint = error
    ? `连接异常 · ${error}`
    : hasDegradedNodes
      ? `部分节点离线或数据过期${version ? ` · ${versionLabel}` : ''}`
      : version
        ? `版本与集群状态 · ${versionLabel}`
        : '版本与集群状态'

  const latestUndo = activeUndoEntries[0] ?? null
  const latestUndoRemain = latestUndo
    ? Math.max(0, Math.ceil(latestUndo.expires_at - effectiveUndoNowSec))
    : 0
  const undoShortcut =
    formatCommandShortcut('pane.undo_close') || formatChordForDisplay('mod+shift+t')
  const toggleSidebarShortcut =
    formatCommandShortcut('chrome.toggle_sidebar') || formatChordForDisplay('mod+b')
  const paletteShortcut =
    formatCommandShortcut('palette.open') || formatChordForDisplay('mod+k')

  const globalDialogs = (
    <>
      <LaunchDialog roster={roster} onAdopted={refresh} />
      <RenameDialog target={ui.rename} onOpenChange={(v) => !v && setUi({ rename: null })} onSaved={refresh} />
      <CommandPalette />
      <ShortcutsDialog open={shortcutsOpen} onOpenChange={setShortcutsOpen} />
      <SettingsDialog />
      <ActivityModeDrawer
        open={activityOpen}
        onOpenChange={setActivityOpen}
        initialFilter={activityFilter}
      />
      <FloatingPanesLayer />
      <QuickTerminalOverlay
        open={quickTermOpen}
        onOpenChange={setQuickTermOpen}
        preferredNodeIp={quickTermNodeIp}
      />
      <PathBrowserDialog
        open={pathBrowserOpen}
        mode={pathBrowserMode}
        onOpenChange={setPathBrowserOpen}
        onQuickLook={(target) => setQuickLookTarget(target)}
      />
      <QuickLookModal target={quickLookTarget} onClose={() => setQuickLookTarget(null)} />
      <WhichKeyHud />
      <UiPromptModal />
      <HostManagerModal
        open={hostManagerOpen}
        onOpenChange={setHostManagerOpen}
        initialTab={hostManagerTab}
      />
      <BusyCloseDialog
        open={Boolean(busyCloseState)}
        title={busyCloseState?.title || '关闭活跃窗格？'}
        items={busyCloseState?.items || []}
        onCancel={() => setBusyCloseState(null)}
        onConfirmClose={() => {
          if (busyCloseState?.kind === 'group') {
            executeCloseGroup(busyCloseState.groupId)
          } else if (busyCloseState?.kind === 'workspace') {
            executeCloseWorkspace(busyCloseState.workspaceId)
          } else if (busyCloseState?.kind === 'floating') {
            executeCloseFloating(busyCloseState.floatingId)
          }
          setBusyCloseState(null)
        }}
        onJumpToItem={(item) => {
          setBusyCloseState(null)
          jumpToSessionKey(item.sessionKey)
        }}
      />

      {/* REX-47: Floating Undo-Close countdown banner (top-14 compact pill on mobile above MobileInput, bottom-4 on desktop; z-[38] strictly below QuickTerminal z-40 & ActivityDrawer z-45 & CommandPalette z-50) */}
      {latestUndo && latestUndoRemain > 0 && (
        <>
          <div key={latestUndo.undo_id} role="status" aria-live="polite" className="sr-only">
            已软关闭「{latestUndo.label || latestUndo.name}」，可撤销关闭
          </div>
          <div className="fixed top-[calc(env(safe-area-inset-top,0px)+56px)] left-1/2 z-[38] flex max-w-[calc(100vw-16px)] -translate-x-1/2 items-center gap-2 rounded-full border border-border/80 bg-popover/96 py-1.5 pr-1.5 pl-3 text-xs text-popover-foreground shadow-lg backdrop-blur-md sm:top-auto sm:bottom-4 sm:gap-2.5 sm:pr-2 sm:pl-3.5 dark:border-white/[0.12] dark:shadow-[0_12px_32px_-10px_rgba(0,0,0,0.55)]">
            <Undo2 className="size-3.5 shrink-0 text-[var(--claude)]" />
            <span className="min-w-0 max-w-[140px] truncate sm:max-w-[200px]">
              已软关闭「{latestUndo.label || latestUndo.name}」
            </span>
            <span
              aria-live="off"
              className="shrink-0 font-mono text-[11px] text-muted-foreground tabular-nums"
            >
              {latestUndoRemain}s
            </span>
            <button
              type="button"
              onClick={() => void restoreLatestUndoable(latestUndo.undo_id)}
              className="shrink-0 rounded-full bg-foreground px-2.5 py-0.5 text-[11px] font-medium whitespace-nowrap text-background transition-opacity hover:opacity-90"
            >
              <span>撤销关闭</span>
              <span className="hidden sm:inline"> ({undoShortcut})</span>
            </button>
          </div>
        </>
      )}

      {/* Remote OAuth / open_url persistent action pill if present */}
      {(() => {
        const safeOpenUrl = safeHttpUrl(runtime.lastOpenUrl?.url)
        if (!safeOpenUrl) return null
        return (
          <div className="fixed top-[calc(env(safe-area-inset-top,0px)+12px)] right-3 z-[35] flex max-w-[min(380px,calc(100vw-24px))] items-center gap-2 rounded-full border border-border/80 bg-popover/96 py-1.5 pr-2 pl-3 text-xs shadow-lg backdrop-blur-md sm:right-4 dark:shadow-xl">
            <ExternalLink className="size-3.5 shrink-0 text-[var(--info)]" />
            <span className="min-w-0 flex-1 truncate font-mono text-[11px]">
              {safeOpenUrl}
            </span>
            <button
              type="button"
              onClick={() => {
                window.open(safeOpenUrl, '_blank', 'noopener,noreferrer')
                clientRuntime.clearLastOpenUrl()
              }}
              className="shrink-0 rounded-full bg-[var(--info)] px-2.5 py-0.5 text-[11px] font-medium whitespace-nowrap text-white"
            >
              打开
            </button>
            <button
              type="button"
              onClick={() => clientRuntime.clearLastOpenUrl()}
              aria-label="关闭链接提示"
              className="text-muted-foreground hover:text-foreground shrink-0 p-0.5"
            >
              <X className="size-3" />
            </button>
          </div>
        )
      })()}
    </>
  )

  if (mobile) {
    const mobileHasAlert: 'waiting' | 'done' | null = needsYou
      ? 'waiting'
      : doneSomewhere
        ? 'done'
        : null

    return (
      <>
        <div
          className="bg-[var(--app-canvas)] fixed inset-x-0 flex flex-col overflow-hidden"
          style={{ top: 'var(--vv-top, 0px)', height: 'var(--vv-h, 100dvh)' }}
        >
          <main className="relative min-h-0 flex-1 overflow-hidden">
            {pane.mainMode === 'overview' ? (
              mobileHomeTab === 'overview' ? (
                <Overview
                  onOpen={openSession}
                  onSwitchToProjects={() => setMobileHomeTab('projects')}
                />
              ) : (
                <SessionSidebar
                  mobile
                  mobileHome
                  onOpenOverview={() => setMobileHomeTab('overview')}
                  onOpenShortcuts={() => setShortcutsOpen(true)}
                  onOpenActivity={() => setActivityOpen(true)}
                  onOpenHostManager={() => {
                    setHostManagerTab('hosts')
                    setHostManagerOpen(true)
                  }}
                />
              )
            ) : (
              <TabGroupStage
                onOpenMobileMenu={() => setMobileMenuOpen(true)}
                mobileHasAlert={mobileHasAlert}
              />
            )}
          </main>

          {mobileMenuOpen && (
            <div
              data-overlay-modal="true"
              className="fixed inset-0 z-[45] flex bg-black/60 backdrop-blur-[2px]"
              onPointerDown={(e) => {
                if (e.target === e.currentTarget) setMobileMenuOpen(false)
              }}
            >
              <div
                role="dialog"
                aria-modal="true"
                aria-label="工作区导航菜单"
                className="relative flex h-full w-[min(304px,calc(100vw-52px))] shadow-2xl"
              >
                <SessionSidebar
                  mobile
                  onAfterSelect={() => setMobileMenuOpen(false)}
                  onOpenOverview={() => {
                    setMobileHomeTab('overview')
                    paneStore.setMainMode('overview')
                  }}
                  onOpenShortcuts={() => setShortcutsOpen(true)}
                  onOpenActivity={() => setActivityOpen(true)}
                  onOpenHostManager={() => {
                    setHostManagerTab('hosts')
                    setHostManagerOpen(true)
                  }}
                />
                <button
                  type="button"
                  onClick={() => setMobileMenuOpen(false)}
                  aria-label="关闭菜单"
                  className="bg-popover/95 text-foreground border-border absolute top-[calc(env(safe-area-inset-top,0px)+12px)] -right-11 flex size-9 items-center justify-center rounded-full border shadow-lg"
                >
                  <X className="size-4" />
                </button>
              </div>
            </div>
          )}
        </div>
        {globalDialogs}
      </>
    )
  }

  // REX-42: 4-position dockable chrome (left / right / top / bottom) + Always / Hover / Hidden visibility
  // Hover & Peek chrome float as fixed z-30 overlays so edge hover NEVER causes PTY SIGWINCH reflow!
  const dock = pane.dockPosition
  const pinnedChromeVisible = pane.chromeVisibility === 'always' && pane.leftOpen
  const overlayChromeVisible =
    !pinnedChromeVisible &&
    (peekChrome || (pane.chromeVisibility === 'hover' && hoverChromeOpen))
  const chromeVisible = pinnedChromeVisible || overlayChromeVisible

  const pinnedSidebarEl = pinnedChromeVisible ? (
    <div
      className={cn(
        'flex shrink-0',
        dock === 'top' || dock === 'bottom' ? 'w-full' : 'h-full',
      )}
    >
      <SessionSidebar
        altHeld={altHeld}
        dockPosition={dock}
        onOpenShortcuts={() => setShortcutsOpen(true)}
        onOpenActivity={() => setActivityOpen(true)}
        onOpenHostManager={() => {
                    setHostManagerTab('hosts')
                    setHostManagerOpen(true)
                  }}
      />
    </div>
  ) : null

  const overlaySidebarEl = overlayChromeVisible ? (
    <div
      ref={overlaySidebarRef}
      onMouseEnter={cancelHoverClose}
      onMouseLeave={(e) => {
        if (pane.chromeVisibility === 'hover' && !peekChrome) {
          scheduleHoverClose(e.relatedTarget)
        }
      }}
      onClickCapture={(e) => {
        const target = e.target as Element | null
        const btn = target?.closest('button[aria-label]')
        if (btn?.getAttribute('aria-label')?.includes('折叠')) {
          cancelHoverClose()
          setPeekChrome(false)
          setHoverChromeOpen(false)
        }
      }}
      className={cn(
        'fixed z-30 flex bg-[var(--worktree-sidebar)]',
        dock === 'left' &&
          'inset-y-0 left-0 border-r border-border/60 shadow-[8px_0_28px_-8px_rgba(0,0,0,0.22)] dark:shadow-[8px_0_40px_-8px_rgba(0,0,0,0.65)]',
        dock === 'right' &&
          'inset-y-0 right-0 border-l border-border/60 shadow-[-8px_0_28px_-8px_rgba(0,0,0,0.22)] dark:shadow-[-8px_0_40px_-8px_rgba(0,0,0,0.65)]',
        dock === 'top' &&
          'inset-x-0 top-0 border-b border-border/60 shadow-[0_8px_24px_-8px_rgba(0,0,0,0.22)] dark:shadow-[0_8px_36px_-8px_rgba(0,0,0,0.65)]',
        dock === 'bottom' &&
          'inset-x-0 bottom-0 border-t border-border/60 shadow-[0_-8px_24px_-8px_rgba(0,0,0,0.22)] dark:shadow-[0_-8px_36px_-8px_rgba(0,0,0,0.65)]',
      )}
    >
      <SessionSidebar
        altHeld={altHeld}
        dockPosition={dock}
        onOpenShortcuts={() => setShortcutsOpen(true)}
        onOpenActivity={() => setActivityOpen(true)}
        onOpenHostManager={() => {
                    setHostManagerTab('hosts')
                    setHostManagerOpen(true)
                  }}
      />
    </div>
  ) : null

  const shellFlexDir =
    dock === 'top'
      ? 'flex-col'
      : dock === 'bottom'
        ? 'flex-col-reverse'
        : dock === 'right'
          ? 'flex-row-reverse'
          : 'flex-row'

  const hiddenHeaderInWorkbench =
    !pinnedChromeVisible &&
    pane.mainMode === 'workbench' &&
    pane.paneHeaderVisibility === 'hidden'

  return (
    <>
      <div className={cn('bg-[var(--app-canvas)] relative flex h-dvh w-screen overflow-hidden', shellFlexDir)}>
        {/* Hover edge sensor when chromeVisibility === 'hover' (z-20 so collapsed expand button at z-[25] is never shadowed) */}
        {pane.chromeVisibility === 'hover' && !hoverChromeOpen && !peekChrome && (
          <div
            onMouseEnter={() => {
              cancelHoverClose()
              setHoverChromeOpen(true)
            }}
            aria-hidden
            className={cn(
              'fixed z-20',
              dock === 'left' && 'top-0 bottom-0 left-0 w-2',
              dock === 'right' && 'top-0 right-0 bottom-0 w-2',
              dock === 'top' && 'top-0 right-0 left-0 h-2',
              dock === 'bottom' && 'right-0 bottom-0 left-0 h-2',
            )}
          />
        )}

        {pinnedSidebarEl}
        {overlaySidebarEl}

        {!chromeVisible && (
          <div
            className={cn(
              'fixed z-[25] flex h-8 items-center gap-1',
              hiddenHeaderInWorkbench
                ? 'top-2 left-2.5 rounded-full border border-border/75 bg-popover/90 px-0.5 shadow-sm backdrop-blur-md dark:border-white/[0.12]'
                : 'top-[4px] left-2.5',
            )}
          >
            <Hint label={`展开工作区栏 (${toggleSidebarShortcut})`} side="bottom">
              <button
                type="button"
                onClick={() => {
                  setPeekChrome(false)
                  setHoverChromeOpen(false)
                  paneStore.setChromeVisibility('always')
                  paneStore.setLeftOpen(true)
                }}
                aria-label="展开工作区栏"
                className="text-muted-foreground hover:bg-[var(--worktree-sidebar-accent)] hover:text-foreground flex size-8 items-center justify-center rounded-lg transition-colors"
              >
                {dock === 'right' ? (
                  <PanelRight className="size-4" />
                ) : (
                  <PanelLeft className="size-4" />
                )}
              </button>
            </Hint>
            {pane.mainMode === 'workbench' && (
              <Hint label="总览" side="bottom">
                <button
                  type="button"
                  onClick={() => paneStore.setMainMode('overview')}
                  aria-label="总览"
                  className="text-muted-foreground hover:bg-[var(--worktree-sidebar-accent)] hover:text-foreground relative flex size-8 items-center justify-center rounded-lg transition-colors"
                >
                  <LayoutGrid className="size-4" />
                  {(needsYou || doneSomewhere) && (
                    <span
                      className={cn('absolute top-1.5 right-1.5 size-1.5 rounded-full', needsYou && 'kore-blink')}
                      style={{ background: needsYou ? 'var(--st-waiting)' : 'var(--st-done)' }}
                      aria-hidden
                    />
                  )}
                </button>
              </Hint>
            )}
          </div>
        )}

        <main className="relative flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden">
          {pane.mainMode === 'overview' ? (
            <>
              <header
                className={cn(
                  'flex h-[var(--chrome-header-h)] shrink-0 items-center justify-between bg-transparent pr-3 select-none',
                  pinnedChromeVisible ? 'pl-2' : 'pl-[52px]',
                )}
              >
                <div className="flex items-center gap-2">
                  <BrandMark className="size-4 shrink-0 text-[var(--claude)]" />
                  <span className="text-foreground text-[13.5px] font-medium">集群总览</span>
                </div>
                <div className="flex items-center gap-1.5">
                  <Hint label="命令面板" shortcut={paletteShortcut} side="bottom">
                    <button
                      type="button"
                      onClick={() => openCommandPalette('all')}
                      aria-label="打开命令面板"
                      className="text-muted-foreground hover:bg-accent hover:text-foreground border-border/60 inline-flex h-7 items-center gap-1.5 rounded-full border px-2.5 text-xs transition-colors"
                    >
                      <Search className="size-3.5" />
                      <span className="font-mono text-[11px]">{paletteShortcut}</span>
                    </button>
                  </Hint>
                  <Hint label={healthHint} side="bottom">
                    <button
                      type="button"
                      onClick={() => openSettings('system')}
                      aria-label={healthHint}
                      className="text-muted-foreground hover:bg-accent hover:text-foreground inline-flex h-7 items-center gap-1.5 rounded-full px-2.5 font-mono text-[11.5px] tabular-nums transition-colors"
                    >
                      {healthDotCls && <span className={cn('size-1.5 shrink-0 rounded-full', healthDotCls)} aria-hidden />}
                      <span>{versionLabel}</span>
                    </button>
                  </Hint>
                </div>
              </header>
              <div
                className={cn(
                  'agy-inset-card bg-card relative min-h-0 flex-1 overflow-hidden rounded-[12px]',
                  (!pinnedChromeVisible || dock !== 'left') && 'ml-2',
                  (!pinnedChromeVisible || dock !== 'right') && 'mr-2',
                  (!pinnedChromeVisible || dock !== 'bottom') && 'mb-2',
                )}
              >
                <Overview onOpen={openSession} />
              </div>
            </>
          ) : (
            <TabGroupStage chromeVisible={pinnedChromeVisible} />
          )}
        </main>
      </div>
      {globalDialogs}
    </>
  )
}

export default function App() {
  return (
    <RosterProvider>
      <Shell />
    </RosterProvider>
  )
}
