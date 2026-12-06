import { useEffect, useRef, useState } from 'react'
import { Columns2, LayoutGrid, Menu, Plus, X } from 'lucide-react'
import { AppRail } from '@/components/shell/AppRail'
import { SessionSidebar } from '@/components/shell/SessionSidebar'
import { InspectorSidebar } from '@/components/shell/InspectorSidebar'
import { FloatingTerminalDrawer } from '@/components/shell/FloatingTerminalDrawer'
import { TabGroupStage } from '@/components/pane/TabGroupStage'
import { Overview, type OpenPayload } from '@/components/overview/Overview'
import { NewSessionDialog } from '@/components/overview/NewSessionDialog'
import { AddMachineDialog } from '@/components/overview/AddMachineDialog'
import { AdoptDialog } from '@/components/overview/AdoptDialog'
import { RenameDialog } from '@/components/overview/RenameDialog'
import { BrandMark } from '@/components/BrandMark'
import { CommandPalette } from '@/components/CommandPalette'
import { SettingsMenu } from '@/components/SettingsMenu'
import { ShortcutsDialog } from '@/components/ShortcutsDialog'
import { SystemDialog } from '@/components/SystemDialog'
import { RosterProvider, useRosterCtx } from '@/lib/roster-context'
import { paneStore, usePaneState, usePaneVersion } from '@/lib/pane/store'
import { useIsMobile } from '@/hooks/useIsMobile'
import { useNotifier } from '@/hooks/useNotifier'
import { buildNodes, emptyLabels, nodeName as nodeNameOf, nodeOrder, sessKey, sessName } from '@/lib/kore'
import { effectiveState, seenStore, useSeenVersion } from '@/lib/seen'
import { setUi, useUi } from '@/lib/ui'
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
  const { roster, fetchedAt, refresh } = useRosterCtx()
  const mobile = useIsMobile()
  const [mobileMenuOpen, setMobileMenuOpen] = useState(false)
  const [shortcutsOpen, setShortcutsOpen] = useState(false)
  const [prevMobile, setPrevMobile] = useState(mobile)
  const bootstrappedRef = useRef(false)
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
  //   ⌘B (left sidebar), ⌘\ (right inspector), ⌘J (floating terminal),
  //   ⌘/ / Ctrl+/ / ? (shortcuts modal), Alt+1..9 (tab switch), Alt+W (close tab),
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
          const gid = paneStore.activeGroupId()
          const g = s.groups[gid]
          const targetTabId = g?.tabIds[digit - 1]
          if (targetTabId) {
            e.preventDefault()
            paneStore.activateTab(gid, targetTabId)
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
            if (s.mainMode === 'workbench') {
              const gid = paneStore.activeGroupId()
              const g = s.groups[gid]
              if (g && g.tabIds.length > 1) {
                const curIdx = g.activeTabId ? g.tabIds.indexOf(g.activeTabId) : 0
                const baseIdx = curIdx >= 0 ? curIdx : 0
                const nextIdx =
                  (baseIdx + (isPrevBracket ? -1 : 1) + g.tabIds.length) % g.tabIds.length
                e.preventDefault()
                paneStore.activateTab(gid, g.tabIds[nextIdx])
              }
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
                if (runtime !== 'structured' && provider !== 'shell') {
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

      // Existing workspace panel shortcuts: ⌘B, ⌘\, ⌘J
      if (key === 'b') {
        e.preventDefault()
        if (paneStore.get().mainMode === 'overview') {
          paneStore.setMainMode('workbench')
          paneStore.setLeftOpen(true)
        } else {
          paneStore.toggleLeft()
        }
      } else if (e.key === '\\') {
        e.preventDefault()
        if (paneStore.get().mainMode === 'overview') {
          paneStore.setMainMode('workbench')
          paneStore.setRightOpen(true)
        } else {
          paneStore.toggleRight()
        }
      } else if (key === 'j') {
        e.preventDefault()
        paneStore.toggleFloatingTerm()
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

  // Narrow-desktop guard: on viewports under 1200px, auto-collapse the right inspector if both
  // sidebars are open on initial load or when crossing below the 1200px threshold.
  useEffect(() => {
    if (mobile || typeof window === 'undefined' || typeof window.matchMedia !== 'function') return
    const mq = window.matchMedia('(max-width: 1199px)')
    const collapseIfCrowded = () => {
      if (!mq.matches) return
      const s = paneStore.get()
      if (s.leftOpen && s.rightOpen) paneStore.setRightOpen(false)
    }
    collapseIfCrowded()
    mq.addEventListener('change', collapseIfCrowded)
    return () => mq.removeEventListener('change', collapseIfCrowded)
  }, [mobile])

  // Keep open session tabs in sync with reality: prune killed sessions on reachable nodes.
  useEffect(() => {
    if (!roster || roster.ok === false) return
    const alive = new Set((roster.sessions || []).map((s) => s.node_ip + '/' + s.name))
    const reachable = new Set((roster.nodes || []).map((n) => n.node_ip))
    paneStore.pruneSessions(alive, reachable)
  }, [roster])

  // Auto-bootstrap on first roster arrival when there are 0 open tabs so the user immediately
  // lands in a live multi-pane workbench.
  useEffect(() => {
    if (bootstrappedRef.current) return
    if (!roster || roster.ok === false) return
    const sessions = roster.sessions || []
    if (sessions.length === 0) return
    bootstrappedRef.current = true
    if (Object.keys(paneStore.get().tabs).length > 0) return

    const prefix = roster.prefix || 'kore-'
    const labels = roster.labels || emptyLabels
    const nodes = buildNodes(roster.nodes || [])
    const sorted = [...sessions].sort((a, b) => {
      const rank = (st: string) => (st === 'waiting' ? 0 : st === 'busy' ? 1 : 2)
      const ra = rank(a.state)
      const rb = rank(b.state)
      if (ra !== rb) return ra - rb
      const ka = nodeOrder(a.node_ip, nodes) + a.name
      const kb = nodeOrder(b.node_ip, nodes) + b.name
      return ka < kb ? -1 : ka > kb ? 1 : 0
    })
    const first = sorted[0]
    paneStore.ensureDefaultSession(
      first,
      sessName(first, labels, prefix),
      nodeNameOf(first.node_ip, nodes, labels),
    )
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
      kind:
        p.session.runtime === 'structured'
          ? 'chat'
          : p.session.default_view === 'chat'
            ? 'chat'
            : p.session.default_view === 'terminal'
              ? 'terminal'
              : undefined,
    })
  }

  const visible = paneStore.visibleSessionKeys()
  const sessions = roster?.sessions || []
  const needsYou = sessions.some((s) => effectiveState(s, visible, fetchedAt) === 'waiting')
  const doneSomewhere = !needsYou && sessions.some((s) => effectiveState(s, visible, fetchedAt) === 'done')

  // Single source of truth for all global dialogs across Workbench and Overview.
  const globalDialogs = (
    <>
      <NewSessionDialog open={ui.newSession} onOpenChange={(v) => setUi({ newSession: v })} roster={roster} />
      <AddMachineDialog open={ui.addMachine} onOpenChange={(v) => setUi({ addMachine: v })} />
      <AdoptDialog open={ui.adopt} onOpenChange={(v) => setUi({ adopt: v })} roster={roster} onAdopted={refresh} />
      <RenameDialog target={ui.rename} onOpenChange={(v) => !v && setUi({ rename: null })} onSaved={refresh} />
      <CommandPalette />
      <ShortcutsDialog open={shortcutsOpen} onOpenChange={setShortcutsOpen} />
      <SystemDialog />
      <FloatingTerminalDrawer />
    </>
  )

  if (mobile) {
    return (
      <>
        <div className="bg-[var(--app-canvas)] flex h-dvh w-screen flex-col overflow-hidden">
          {/* Clean mobile top bar */}
          <header className="bg-[var(--worktree-sidebar)] border-[var(--worktree-sidebar-border)] flex h-11 shrink-0 items-center gap-1.5 border-b px-2">
            <button
              type="button"
              onClick={() => setMobileMenuOpen(true)}
              aria-label="打开会话菜单"
              className="text-muted-foreground hover:bg-[var(--worktree-sidebar-accent)] hover:text-foreground flex size-8 items-center justify-center rounded-md transition-colors"
            >
              <Menu className="size-4" />
            </button>
            <BrandMark className="size-4 shrink-0 text-[var(--claude)]" />
            <div className="bg-muted/80 ml-1 flex items-center gap-0.5 rounded-md p-0.5">
              <button
                type="button"
                onClick={() => paneStore.setMainMode('workbench')}
                aria-pressed={pane.mainMode === 'workbench'}
                className={cn(
                  'flex h-6 items-center gap-1 rounded-sm border px-2 text-xs font-medium transition-colors',
                  pane.mainMode === 'workbench'
                    ? 'bg-[var(--segment-active)] border-[var(--segment-active-border)] text-foreground shadow-2xs'
                    : 'border-transparent text-muted-foreground',
                )}
              >
                <Columns2 className="size-3.5" />
                <span>工作台</span>
              </button>
              <button
                type="button"
                onClick={() => paneStore.setMainMode('overview')}
                aria-pressed={pane.mainMode === 'overview'}
                className={cn(
                  'relative flex h-6 items-center gap-1 rounded-sm border px-2 text-xs font-medium transition-colors',
                  pane.mainMode === 'overview'
                    ? 'bg-[var(--segment-active)] border-[var(--segment-active-border)] text-foreground shadow-2xs'
                    : 'border-transparent text-muted-foreground',
                )}
              >
                <LayoutGrid className="size-3.5" />
                <span>总览</span>
                {(needsYou || doneSomewhere) && (
                  <span
                    className={cn('size-1.5 rounded-full', needsYou && 'kore-blink')}
                    style={{ background: needsYou ? 'var(--st-waiting)' : 'var(--st-done)' }}
                    aria-hidden
                  />
                )}
              </button>
            </div>
            <div className="ml-auto flex items-center gap-1">
              <button
                type="button"
                onClick={() => setUi({ newSession: true })}
                aria-label="新建会话"
                className="text-muted-foreground hover:bg-[var(--worktree-sidebar-accent)] hover:text-foreground flex size-8 items-center justify-center rounded-md transition-colors"
              >
                <Plus className="size-4" />
              </button>
              <SettingsMenu placement="topbar" />
            </div>
          </header>

          {/* Full-bleed mobile stage or overview */}
          <main className="relative min-h-0 flex-1 overflow-hidden">
            {pane.mainMode === 'overview' ? (
              <Overview onOpen={openSession} />
            ) : (
              <TabGroupStage />
            )}
          </main>

          {/* Slide-over SessionSidebar drawer */}
          {mobileMenuOpen && (
            <div
              className="fixed inset-0 z-40 flex bg-black/45 backdrop-blur-[1px]"
              onClick={() => setMobileMenuOpen(false)}
            >
              <div
                className="relative flex h-full w-[min(300px,85vw)] shadow-2xl"
                onClick={(e) => e.stopPropagation()}
              >
                <SessionSidebar mobile onAfterSelect={() => setMobileMenuOpen(false)} />
                <button
                  type="button"
                  onClick={() => setMobileMenuOpen(false)}
                  aria-label="关闭菜单"
                  className="bg-card/90 text-foreground border-border absolute top-2 -right-10 flex size-8 items-center justify-center rounded-full border shadow-md"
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

  return (
    <>
      <div className="bg-[var(--app-canvas)] flex h-dvh w-screen overflow-hidden">
        <AppRail />
        {pane.mainMode === 'workbench' && pane.leftOpen && <SessionSidebar />}
        <main className="relative min-h-0 min-w-0 flex-1 overflow-hidden">
          {pane.mainMode === 'overview' ? (
            <Overview onOpen={openSession} />
          ) : (
            <TabGroupStage />
          )}
        </main>
        {pane.mainMode === 'workbench' && pane.rightOpen && <InspectorSidebar />}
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
