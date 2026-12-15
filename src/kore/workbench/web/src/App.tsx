import { useEffect, useRef, useState } from 'react'
import { LayoutGrid, PanelLeft, Search, X } from 'lucide-react'
import { SessionSidebar } from '@/components/shell/SessionSidebar'
import { TabGroupStage } from '@/components/pane/TabGroupStage'
import { Overview, type OpenPayload } from '@/components/overview/Overview'
import { LaunchDialog } from '@/components/overview/LaunchDialog'
import { RenameDialog } from '@/components/overview/RenameDialog'
import { BrandMark } from '@/components/BrandMark'
import { CommandPalette, openCommandPalette } from '@/components/CommandPalette'
import { Hint } from '@/components/Hint'
import { ShortcutsDialog } from '@/components/ShortcutsDialog'
import { SettingsDialog } from '@/components/SettingsMenu'
import { RosterProvider, useRosterCtx } from '@/lib/roster-context'
import { isTerminalOnlyProvider } from '@/lib/runtime/client-runtime'
import { paneStore, usePaneState, usePaneVersion } from '@/lib/pane/store'
import { useIsMobile } from '@/hooks/useIsMobile'
import { useNotifier } from '@/hooks/useNotifier'
import { buildNodes, emptyLabels, nodeName as nodeNameOf, sessKey, sessName } from '@/lib/kore'
import { effectiveState, seenStore, useSeenVersion } from '@/lib/seen'
import { openSettings, setUi, useUi } from '@/lib/ui'
import { cn } from '@/lib/utils'

function isEditableOrTerminalTarget(target: EventTarget | null): boolean {
  if (!(target instanceof Element)) return false
  if (
    target.closest(
      'input, textarea, select, [contenteditable=""], [contenteditable="true"], .xterm',
    )
  ) {
    return true
  }
  return target instanceof HTMLElement && target.isContentEditable
}

function Shell() {
  const paneVersion = usePaneVersion()
  const pane = usePaneState()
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
  const [shortcutsOpen, setShortcutsOpen] = useState(false)
  const [prevMobile, setPrevMobile] = useState(mobile)
  const rosterRef = useRef(roster)
  useEffect(() => {
    rosterRef.current = roster
  }, [roster])

  // Close mobile drawer when switching back to desktop breakpoint (without cascading effect).
  if (prevMobile !== mobile) {
    setPrevMobile(mobile)
    if (!mobile && mobileMenuOpen) setMobileMenuOpen(false)
  }

  useNotifier()

  // Global keyboard-first workspace shortcuts:
  //   ⌘B (left sidebar), ⌘/ / Ctrl+/ / ? (shortcuts modal),
  //   Alt+1..9 (tab switch), Alt+W (close tab),
  //   ⌘⇧[ / ⌘⇧] (prev/next tab), ⌘⇧M (toggle Chat | Terminal mode in-place).
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.isComposing) return
      const inEditable = isEditableOrTerminalTarget(e.target)
      const key = e.key.toLowerCase()

      // Alt+1..9 and Alt+W are safe even while focused in inputs or xterm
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

        if (e.code === 'KeyW' || key === 'w') {
          const s = paneStore.get()
          if (s.mainMode === 'workbench') {
            const gid = paneStore.activeGroupId()
            const g = s.groups[gid]
            if (g?.activeTabId) {
              e.preventDefault()
              paneStore.closeTab(gid, g.activeTabId)
            }
          }
          return
        }
        return
      }

      // Bare `?` opens shortcuts cheatsheet when not typing in an input or terminal
      if (!e.metaKey && !e.ctrlKey && !e.altKey && e.key === '?') {
        if (!inEditable) {
          e.preventDefault()
          setShortcutsOpen((v) => !v)
        }
        return
      }

      const mod = e.metaKey || e.ctrlKey
      if (!mod || e.altKey) return

      // ⌘/ (safe everywhere) or Ctrl+/ (outside editable/xterm) -> toggle ShortcutsDialog
      if (!e.shiftKey && (e.key === '/' || e.code === 'Slash')) {
        if (e.metaKey || !inEditable) {
          e.preventDefault()
          setShortcutsOpen((v) => !v)
        }
        return
      }

      // ⌘⇧[ / ⌘⇧] (Meta safe everywhere; Ctrl+Shift guarded outside editable/xterm) -> prev / next tab
      if (e.shiftKey) {
        const isPrevBracket = e.code === 'BracketLeft' || e.key === '[' || e.key === '{'
        const isNextBracket = e.code === 'BracketRight' || e.key === ']' || e.key === '}'
        if (isPrevBracket || isNextBracket) {
          if (e.metaKey || !inEditable) {
            const s = paneStore.get()
            if (s.mainMode === 'workbench' && s.workspaceOrder.length > 1) {
              const curIdx = s.workspaceOrder.indexOf(s.activeWorkspaceId)
              const baseIdx = curIdx >= 0 ? curIdx : 0
              const nextIdx =
                (baseIdx + (isPrevBracket ? -1 : 1) + s.workspaceOrder.length) %
                s.workspaceOrder.length
              e.preventDefault()
              paneStore.activateWorkspace(s.workspaceOrder[nextIdx])
            }
          }
          return
        }

        // ⌘⇧M / Ctrl+Shift+M -> toggle Chat | Terminal mode in-place on active session tab
        if (e.code === 'KeyM' || key === 'm') {
          if (!inEditable) {
            const s = paneStore.get()
            if (s.mainMode === 'workbench') {
              const tab = paneStore.activeTab()
              if (tab && (tab.kind === 'chat' || tab.kind === 'terminal')) {
                const liveSess = rosterRef.current?.sessions?.find(
                  (x) => x.node_ip === tab.node_ip && x.name === tab.name,
                )
                const runtime = liveSess?.runtime || tab.runtime
                const provider = liveSess?.provider || tab.provider
                if (runtime !== 'structured' && !isTerminalOnlyProvider(provider)) {
                  e.preventDefault()
                  paneStore.setTabMode(tab.id, tab.kind === 'chat' ? 'terminal' : 'chat')
                }
              }
            }
          }
          return
        }
        return
      }

      // Workspace sidebar shortcut: ⌘B
      if (key === 'b') {
        e.preventDefault()
        if (paneStore.get().mainMode === 'overview') {
          paneStore.setMainMode('workbench')
          paneStore.setLeftOpen(true)
        } else {
          paneStore.toggleLeft()
        }
      }
    }
    const onOpenShortcuts = () => setShortcutsOpen(true)
    document.addEventListener('keydown', onKey)
    window.addEventListener('kore:open-shortcuts-dialog', onOpenShortcuts)
    return () => {
      document.removeEventListener('keydown', onKey)
      window.removeEventListener('kore:open-shortcuts-dialog', onOpenShortcuts)
    }
  }, [])

  // Keep all workspaces in sync with live cluster reality: prune killed sessions across every
  // workspace, refresh live cwd/labels, and auto-seed workspaces for active persistent sessions.
  useEffect(() => {
    if (!roster || roster.ok === false) return
    const prefix = roster.prefix || 'kore-'
    const labels = roster.labels || emptyLabels
    const nodes = buildNodes(roster.nodes || [])
    const reachable = new Set((roster.nodes || []).map((n) => n.node_ip))
    paneStore.syncRoster(roster.sessions || [], reachable, labels, prefix, nodes)
  }, [roster])

  // Deep link `?session=<node_ip>/<name>` (used by server-side Infoflow/Bark/Webhook alerts)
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

  // Clear the one-shot "done" reminder for any session currently visible in a pane.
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

  // Single source of truth for all global dialogs across Workbench and Overview.
  const globalDialogs = (
    <>
      <LaunchDialog roster={roster} onAdopted={refresh} />
      <RenameDialog target={ui.rename} onOpenChange={(v) => !v && setUi({ rename: null })} onSaved={refresh} />
      <CommandPalette />
      <ShortcutsDialog open={shortcutsOpen} onOpenChange={setShortcutsOpen} />
      <SettingsDialog />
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
          {/* Mobile navigation stack:
              - Home (mainMode === 'overview') toggles seamlessly between Sidebar-style Projects tree
                and Cluster Overview via a unified [项目 | 总览] header switcher
              - Session view (mainMode === 'workbench') owns its 52px header ([← Title] ... [··· 对话|终端]) */}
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
                />
              )
            ) : (
              <TabGroupStage
                onOpenMobileMenu={() => setMobileMenuOpen(true)}
                mobileHasAlert={mobileHasAlert}
              />
            )}
          </main>

          {/* Optional slide-over SessionSidebar drawer (reachable from session `···` menu) */}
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

  // Unified single-shell desktop layout: persistent left sidebar stays anchored across both
  // Workbench and Overview (T3 Code / Linear spatial consistency — no jumping chrome).
  return (
    <>
      <div className="bg-[var(--app-canvas)] flex h-dvh w-screen overflow-hidden">
        {pane.leftOpen ? (
          <SessionSidebar onOpenShortcuts={() => setShortcutsOpen(true)} />
        ) : (
          <div className="fixed top-[4px] left-2.5 z-20 flex h-8 items-center gap-1">
            <Hint label="展开左侧栏 (⌘B)" side="bottom">
              <button
                type="button"
                onClick={() => paneStore.setLeftOpen(true)}
                aria-label="展开左侧会话栏"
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
                  pane.leftOpen ? 'pl-2' : 'pl-[84px]',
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
                      onClick={openCommandPalette}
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
                  !pane.leftOpen && 'ml-2',
                )}
              >
                <Overview onOpen={openSession} />
              </div>
            </>
          ) : (
            <TabGroupStage />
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
