import { useCallback, useEffect, useRef, useState } from 'react'
import { ExternalLink, LayoutGrid, PanelLeft, Search, Undo2, X } from 'lucide-react'
import { toast } from 'sonner'
import { SessionSidebar } from '@/components/shell/SessionSidebar'
import { ActivityModeDrawer } from '@/components/shell/ActivityModeDrawer'
import { BusyCloseDialog } from '@/components/shell/BusyCloseDialog'
import { FloatingPanesLayer } from '@/components/shell/FloatingPanesLayer'
import { HostManagerModal } from '@/components/shell/HostManagerModal'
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
import { useNotifier } from '@/hooks/useNotifier'
import { activityStore, type BusyCloseItem } from '@/lib/activity'
import {
  kUndoCloseRestore,
  kUndoCloseSoftClose,
  safeHttpUrl,
  type LayoutSyncPayload,
} from '@/lib/api'
import { keybindingsStore, RESIZE_KEY_MODE } from '@/lib/keybindings'
import { buildNodes, emptyLabels, nodeName as nodeNameOf, sessKey, sessName } from '@/lib/kore'
import { paneStore, usePaneState, usePaneVersion } from '@/lib/pane/store'
import { kwsSendControl, rexTermSettings } from '@/lib/rex-term-bridge'
import { RosterProvider, useRosterCtx } from '@/lib/roster-context'
import {
  clientRuntime,
  isTerminalOnlyProvider,
  useClientRuntime,
  type OpenUrlNotice,
} from '@/lib/runtime/client-runtime'
import { effectiveState, seenStore, useSeenVersion } from '@/lib/seen'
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

function Shell() {
  const paneVersion = usePaneVersion()
  const pane = usePaneState()
  const runtime = useClientRuntime()
  useSeenVersion()
  const ui = useUi()
  const { roster, error, fetchedAt, refresh } = useRosterCtx()
  const mobile = useIsMobile()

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
  const [activityFilter, setActivityFilter] = useState<'all' | 'blocked' | 'done'>('all')
  const [quickTermOpen, setQuickTermOpen] = useState(false)
  const [quickTermNodeIp, setQuickTermNodeIp] = useState<string | undefined>(undefined)
  const [pathBrowserOpen, setPathBrowserOpen] = useState(false)
  const [pathBrowserMode, setPathBrowserMode] = useState<'insert' | 'goto'>('insert')
  const [quickLookTarget, setQuickLookTarget] = useState<QuickLookTarget | null>(null)
  const [hostManagerOpen, setHostManagerOpen] = useState(false)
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
    | null
  >(null)
  const [altHeld, setAltHeld] = useState(false)
  const [hoverChromeOpen, setHoverChromeOpen] = useState(false)
  const [peekChrome, setPeekChrome] = useState(false)
  const [undoNowSec, setUndoNowSec] = useState(() => Math.floor(Date.now() / 1000))

  const [prevMobile, setPrevMobile] = useState(mobile)
  const rosterRef = useRef(roster)
  useEffect(() => {
    rosterRef.current = roster
  }, [roster])

  if (prevMobile !== mobile) {
    setPrevMobile(mobile)
    if (!mobile && mobileMenuOpen) setMobileMenuOpen(false)
  }

  useNotifier()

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

  // Countdown tick for Undo-Close floating banner
  const activeUndoEntries = runtime.undoableEntries.filter((e) => e.expires_at > undoNowSec)
  useEffect(() => {
    if (runtime.undoableEntries.length === 0) return
    const t = setInterval(() => setUndoNowSec(Math.floor(Date.now() / 1000)), 1000)
    return () => clearInterval(t)
  }, [runtime.undoableEntries.length])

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
      provider: live?.provider,
      runtime: live?.runtime,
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
      const graceSecs = rexTermSettings.undoableForSecsGet()
      if (graceSecs <= 0 || tabs.length === 0) return
      const seen = new Set<string>()
      for (const tab of tabs) {
        const key = `${tab.node_ip}/${tab.name}`
        if (seen.has(key)) continue
        seen.add(key)
        paneStore.markUndoProtected(tab.node_ip, tab.name, graceSecs)
        const sentWs = kwsSendControl({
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
    (groupId: string) => {
      const s = paneStore.get()
      const g = s.groups[groupId]
      if (!g) return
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
        return
      }
      executeCloseGroup(groupId)
    },
    [executeCloseGroup],
  )

  const requestCloseWorkspaceWithGuard = useCallback(
    (workspaceId: string) => {
      const s = paneStore.get()
      const ws = s.workspaces[workspaceId]
      if (!ws) return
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
        return
      }
      executeCloseWorkspace(workspaceId)
    },
    [executeCloseWorkspace],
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
        const sentWs = kwsSendControl({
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
    const onHostManagerOpen = () => setHostManagerOpen(true)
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
      window.removeEventListener('kore:jump-to-session', onJumpSession)
      window.removeEventListener('kore:open-url', onOpenUrl)
      window.removeEventListener('kore:open-shortcuts-dialog', onOpenShortcuts)
    }
  }, [jumpToSessionKey, requestCloseGroupWithGuard, requestCloseWorkspaceWithGuard, restoreLatestUndoable])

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
          paneStore.setPaneHeaderVisibility(
            s.paneHeaderVisibility === 'hidden' ? 'always' : 'hidden',
          )
          return
        case 'quick_terminal.toggle':
          setQuickTermOpen((v) => !v)
          return
        case 'hosts.open':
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
            const provider = liveSess?.provider || activeTab.provider
            if (runtimeKind !== 'structured' && !isTerminalOnlyProvider(provider)) {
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
        case 'term.find':
          if (activeTab?.kind === 'terminal') {
            window.dispatchEvent(
              new CustomEvent('kore:term-search-open', { detail: { winId: activeTab.id } }),
            )
          }
          return
        case 'term.copy_mode':
          if (activeTab?.kind === 'terminal') {
            window.dispatchEvent(
              new CustomEvent('kore:term-copy-mode-toggle', { detail: { winId: activeTab.id } }),
            )
          }
          return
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

      // Special guard for `term.find` (⌘F): only intercept if active tab is terminal;
      // let ChatView handle its own ⌘F ThreadFindBar otherwise.
      if (res.commandId === 'term.find') {
        const activeTab = paneStore.activeTab()
        if (!activeTab || activeTab.kind !== 'terminal') return
      }

      e.preventDefault()
      e.stopPropagation()
      if (res.commandId) {
        executeCommand(res.commandId)
      }
    }

    document.addEventListener('keydown', onKey)
    return () => document.removeEventListener('keydown', onKey)
  }, [requestCloseGroupWithGuard, restoreLatestUndoable, triggerQuickLook])

  // Sync live cluster roster into workspaces
  useEffect(() => {
    if (!roster || roster.ok === false) return
    const prefix = roster.prefix || 'kore-'
    const labels = roster.labels || emptyLabels
    const nodes = buildNodes(roster.nodes || [])
    const reachable = new Set((roster.nodes || []).map((n) => n.node_ip))
    paneStore.syncRoster(roster.sessions || [], reachable, labels, prefix, nodes)
  }, [roster])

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
    paneStore.openSession({
      node_ip: hit.node_ip,
      name: hit.name,
      writable: hit.writable,
      label: labels.sessions[sessKey(hit)]?.name || sessName(hit, labels, prefix),
      node: nodeNameOf(hit.node_ip, nodes, labels),
      provider: hit.provider,
      runtime: hit.runtime,
      cwd: hit.live_cwd || hit.cwd,
      kind: hit.runtime === 'structured' ? 'chat' : undefined,
      defaultKind: hit.default_view,
    })
    qs.delete('session')
    const nextUrl = location.pathname + (qs.toString() ? `?${qs.toString()}` : '') + location.hash
    history.replaceState(null, '', nextUrl)
  }, [roster])

  // Clear one-shot "done" reminder for visible sessions
  useEffect(() => {
    if (!roster || roster.ok === false) return
    const vis = paneStore.visibleSessionKeys()
    if (!vis.size) return
    for (const s of roster.sessions || []) {
      if (vis.has(sessKey(s))) seenStore.markSeen(sessKey(s), s.state_since)
    }
  }, [roster, paneVersion])

  const openSession = (p: OpenPayload) => {
    paneStore.setMainMode('workbench')
    paneStore.openSession({
      node_ip: p.session.node_ip,
      name: p.session.name,
      writable: p.session.writable,
      label:
        p.labels.sessions[p.session.node_ip + '/' + p.session.name]?.name ||
        sessName(p.session, p.labels, p.prefix),
      node: nodeNameOf(p.session.node_ip, p.nodes, p.labels),
      provider: p.session.provider,
      runtime: p.session.runtime,
      cwd: p.session.live_cwd || p.session.cwd,
      kind: p.session.runtime === 'structured' ? 'chat' : undefined,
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
  const latestUndoRemain = latestUndo ? Math.max(0, Math.ceil(latestUndo.expires_at - undoNowSec)) : 0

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
      <HostManagerModal open={hostManagerOpen} onOpenChange={setHostManagerOpen} />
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
          }
          setBusyCloseState(null)
        }}
        onJumpToItem={(item) => {
          setBusyCloseState(null)
          jumpToSessionKey(item.sessionKey)
        }}
      />

      {/* REX-47: Floating Undo-Close countdown banner */}
      {latestUndo && latestUndoRemain > 0 && (
        <div
          role="status"
          className="fixed bottom-4 left-1/2 z-40 flex -translate-x-1/2 items-center gap-2.5 rounded-full border border-border/80 bg-popover/96 py-1.5 pr-2 pl-3.5 text-xs text-popover-foreground shadow-[0_12px_32px_-10px_rgba(0,0,0,0.55)] backdrop-blur-md dark:border-white/[0.12]"
        >
          <Undo2 className="size-3.5 text-[var(--claude)]" />
          <span className="max-w-[200px] truncate">
            已软关闭「{latestUndo.label || latestUndo.name}」
          </span>
          <span className="font-mono text-[11px] text-muted-foreground tabular-nums">
            {latestUndoRemain}s
          </span>
          <button
            type="button"
            onClick={() => void restoreLatestUndoable(latestUndo.undo_id)}
            className="rounded-full bg-foreground px-2.5 py-0.5 text-[11px] font-medium text-background transition-opacity hover:opacity-90"
          >
            撤销关闭 (⌘⇧T)
          </button>
        </div>
      )}

      {/* Remote OAuth / open_url persistent action pill if present */}
      {(() => {
        const safeOpenUrl = safeHttpUrl(runtime.lastOpenUrl?.url)
        if (!safeOpenUrl) return null
        return (
          <div className="fixed top-3 right-4 z-45 flex max-w-[380px] items-center gap-2 rounded-full border border-border/80 bg-popover/96 py-1.5 pr-2 pl-3 text-xs shadow-xl backdrop-blur-md">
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
              className="rounded-full bg-[var(--info)] px-2.5 py-0.5 text-[11px] font-medium text-white"
            >
              打开
            </button>
            <button
              type="button"
              onClick={() => clientRuntime.clearLastOpenUrl()}
              aria-label="关闭链接提示"
              className="text-muted-foreground hover:text-foreground p-0.5"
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
        <div className="bg-[var(--app-canvas)] flex h-dvh w-screen flex-col overflow-hidden">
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
                  onOpenHostManager={() => setHostManagerOpen(true)}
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
              className="fixed inset-0 z-40 flex bg-black/60 backdrop-blur-[2px]"
              onClick={() => setMobileMenuOpen(false)}
            >
              <div
                className="relative flex h-full w-[min(304px,86vw)] shadow-2xl"
                onClick={(e) => e.stopPropagation()}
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
                  onOpenHostManager={() => setHostManagerOpen(true)}
                />
                <button
                  type="button"
                  onClick={() => setMobileMenuOpen(false)}
                  aria-label="关闭菜单"
                  className="bg-popover/95 text-foreground border-border absolute top-3 -right-11 flex size-8 items-center justify-center rounded-full border shadow-lg"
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
  const dock = pane.dockPosition
  const chromeVisible =
    peekChrome ||
    (pane.chromeVisibility === 'always' && pane.leftOpen) ||
    (pane.chromeVisibility === 'hover' && hoverChromeOpen)

  const sidebarEl = chromeVisible ? (
    <div
      onMouseLeave={() => {
        if (pane.chromeVisibility === 'hover') setHoverChromeOpen(false)
      }}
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
        onOpenHostManager={() => setHostManagerOpen(true)}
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

  return (
    <>
      <div className={cn('bg-[var(--app-canvas)] relative flex h-dvh w-screen overflow-hidden', shellFlexDir)}>
        {/* Hover edge sensor when chromeVisibility === 'hover' */}
        {pane.chromeVisibility === 'hover' && !hoverChromeOpen && (
          <div
            onMouseEnter={() => setHoverChromeOpen(true)}
            aria-hidden
            className={cn(
              'fixed z-30',
              dock === 'left' && 'top-0 bottom-0 left-0 w-2',
              dock === 'right' && 'top-0 right-0 bottom-0 w-2',
              dock === 'top' && 'top-0 right-0 left-0 h-2',
              dock === 'bottom' && 'right-0 bottom-0 left-0 h-2',
            )}
          />
        )}

        {sidebarEl}

        {!chromeVisible && (
          <div className="fixed top-[4px] left-2.5 z-20 flex h-8 items-center gap-1">
            <Hint label="展开工作区栏 (⌘B)" side="bottom">
              <button
                type="button"
                onClick={() => {
                  paneStore.setChromeVisibility('always')
                  paneStore.setLeftOpen(true)
                }}
                aria-label="展开工作区栏"
                className="text-muted-foreground hover:bg-[var(--worktree-sidebar-accent)] hover:text-foreground flex size-8 items-center justify-center rounded-lg transition-colors"
              >
                <PanelLeft className="size-4" />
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
                  chromeVisible && dock === 'left' ? 'pl-2' : 'pl-[84px]',
                )}
              >
                <div className="flex items-center gap-2">
                  <BrandMark className="size-4 shrink-0 text-[var(--claude)]" />
                  <span className="text-foreground text-[13.5px] font-medium">集群总览</span>
                </div>
                <div className="flex items-center gap-1.5">
                  <Hint label="命令面板" shortcut="⌘K" side="bottom">
                    <button
                      type="button"
                      onClick={() => openCommandPalette('all')}
                      aria-label="打开命令面板"
                      className="text-muted-foreground hover:bg-accent hover:text-foreground border-border/60 inline-flex h-7 items-center gap-1.5 rounded-full border px-2.5 text-xs transition-colors"
                    >
                      <Search className="size-3.5" />
                      <span className="font-mono text-[11px]">⌘K</span>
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
                  'agy-inset-card bg-card relative mr-2 mb-2 min-h-0 flex-1 overflow-hidden rounded-[12px]',
                  (!chromeVisible || dock !== 'left') && 'ml-2',
                )}
              >
                <Overview onOpen={openSession} />
              </div>
            </>
          ) : (
            <TabGroupStage chromeVisible={chromeVisible} />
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
