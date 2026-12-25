import { useCallback, useEffect, useMemo, useState } from 'react'
import { ExternalLink, LayoutGrid, PanelLeft, Search, X } from 'lucide-react'
import { Toaster, toast } from 'sonner'
import { BrandMark } from '@/components/icons/BrandMark'
import { CommandPalette } from '@/components/shell/CommandPalette'
import { Sidebar } from '@/components/shell/Sidebar'
import { wsHealthMeta } from '@/components/shell/helpers'
import { SplitStage } from '@/components/stage/SplitStage'
import { getActiveSessionView, getActiveWindowView } from '@/core/objectModel'
import type { PanelConfig } from '@/core/protocol'
import { koreRpc } from '@/core/rpc'
import { appStore, useAppStore } from '@/core/store'
import { useI18n } from '@/core/useI18n'
import type { PaneTab, SessionBlock } from '@/core/types'
import { cn } from '@/core/utils'
import { BrowserView } from '@/views/BrowserView'
import { ConnectScreen } from '@/views/ConnectScreen'
import { FilesView } from '@/views/FilesView'
import { HostManagerModal } from '@/views/HostManagerModal'
import { OverviewView } from '@/views/OverviewView'
import { PairHostModal } from '@/views/PairHostModal'
import { SettingsModal } from '@/views/SettingsModal'
import { ShareModal } from '@/views/ShareModal'
import { ShareView } from '@/views/ShareView'
import type { BeforeInstallPromptEvent } from '@/views/viewUtils'

interface UiPromptState {
  id: string
  title: string
  message: string
  kind: 'info' | 'confirm' | 'input'
  placeholder?: string
  defaultValue?: string
}

function useIsMobile(): boolean {
  const [mobile, setMobile] = useState(() =>
    typeof window !== 'undefined' ? window.matchMedia('(max-width: 767px)').matches : false,
  )
  useEffect(() => {
    const mq = window.matchMedia('(max-width: 767px)')
    const onChange = (e: MediaQueryListEvent) => setMobile(e.matches)
    setMobile(mq.matches)
    mq.addEventListener('change', onChange)
    return () => mq.removeEventListener('change', onChange)
  }, [])
  return mobile
}

export function App() {
  if (typeof window !== 'undefined' && window.location.pathname.startsWith('/s/')) {
    return (
      <>
        <ShareView />
        <Toaster position="bottom-right" richColors />
      </>
    )
  }
  return <WorkbenchApp />
}

function WorkbenchApp() {
  const state = useAppStore()
  const { t, lang } = useI18n()
  const mobile = useIsMobile()
  const [paletteOpen, setPaletteOpen] = useState(false)
  const [hostsOpen, setHostsOpen] = useState(false)
  const [pairOpen, setPairOpen] = useState(false)
  const [settingsOpen, setSettingsOpen] = useState(false)
  const [mobileHomeTab, setMobileHomeTab] = useState<'projects' | 'overview'>('projects')
  const [mobileMenuOpen, setMobileMenuOpen] = useState(false)
  const [shareSession, setShareSession] = useState<SessionBlock | null>(null)
  const [uiPrompt, setUiPrompt] = useState<UiPromptState | null>(null)
  const [uiPromptValue, setUiPromptValue] = useState('')
  const [installPrompt, setInstallPrompt] = useState<BeforeInstallPromptEvent | null>(null)

  useEffect(() => {
    void appStore.bootstrap()
  }, [])

  // Sync Antigravity Onyx .dark class + density + theme-color + mobile shell lock on <html>
  useEffect(() => {
    const isDark = state.prefs.theme !== 'light'
    document.documentElement.classList.toggle('dark', isDark)
    document.documentElement.classList.toggle('light', !isDark)
    const meta = document.querySelector('meta[name="theme-color"]')
    if (meta) meta.setAttribute('content', isDark ? '#111114' : '#f3f4f6')
  }, [state.prefs.theme])

  useEffect(() => {
    document.documentElement.dataset.density = state.prefs.density || 'comfortable'
  }, [state.prefs.density])

  useEffect(() => {
    document.documentElement.classList.toggle('kore-mobile-shell', mobile)
    return () => {
      document.documentElement.classList.remove('kore-mobile-shell')
    }
  }, [mobile])

  useEffect(() => {
    const onBeforeInstall = (e: Event) => {
      e.preventDefault()
      setInstallPrompt(e as BeforeInstallPromptEvent)
    }
    const onInstalled = () => setInstallPrompt(null)
    window.addEventListener('beforeinstallprompt', onBeforeInstall)
    window.addEventListener('appinstalled', onInstalled)
    return () => {
      window.removeEventListener('beforeinstallprompt', onBeforeInstall)
      window.removeEventListener('appinstalled', onInstalled)
    }
  }, [])

  useEffect(() => {
    const onPrompt = (ev: Event) => {
      const detail = (ev as CustomEvent<Record<string, unknown>>).detail
      if (!detail || typeof detail.id !== 'string') return
      const kind = detail.kind === 'confirm' || detail.kind === 'input' ? detail.kind : 'info'
      const defaultValue =
        typeof detail.defaultValue === 'string'
          ? detail.defaultValue
          : typeof detail.default_value === 'string'
            ? detail.default_value
            : typeof detail.value === 'string'
              ? detail.value
              : ''
      setUiPromptValue(defaultValue)
      setUiPrompt({
        id: detail.id,
        title: typeof detail.title === 'string' && detail.title ? detail.title : t('app.promptTitle'),
        message: typeof detail.message === 'string' ? detail.message : '',
        kind,
        placeholder: typeof detail.placeholder === 'string' ? detail.placeholder : undefined,
        defaultValue,
      })
    }
    const onPromptEnded = (ev: Event) => {
      const detail = (ev as CustomEvent<{ id?: string }>).detail
      setUiPrompt((cur) => (cur && detail?.id === cur.id ? null : cur))
    }
    const onDesktopNote = (ev: Event) => {
      const detail = (ev as CustomEvent<{ title?: string; body?: string }>).detail
      if (!detail) return
      const heading = detail.title?.trim() || t('app.terminalNotification')
      const body = detail.body?.trim() || ''
      toast(heading, body ? { description: body } : undefined)
    }
    window.addEventListener('kore:ui-prompt', onPrompt)
    window.addEventListener('kore:ui-prompt-ended', onPromptEnded)
    window.addEventListener('kore:desktop-notification', onDesktopNote)
    return () => {
      window.removeEventListener('kore:ui-prompt', onPrompt)
      window.removeEventListener('kore:ui-prompt-ended', onPromptEnded)
      window.removeEventListener('kore:desktop-notification', onDesktopNote)
    }
  }, [t])

  useEffect(() => {
    if (!state.authenticated) return
    const onKeyDown = (e: KeyboardEvent) => {
      const mod = e.metaKey || e.ctrlKey
      const key = e.key.toLowerCase()
      if ((mod && !e.shiftKey && key === 'k') || (mod && e.shiftKey && key === 'p')) {
        e.preventDefault()
        setPaletteOpen((v) => !v)
        return
      }
      if ((mod && key === '\\') || (mod && !e.altKey && key === 'd')) {
        e.preventDefault()
        const snap = appStore.getSnapshot()
        const sv = getActiveSessionView(snap.model)
        const win = getActiveWindowView(snap.model)
        if (sv && win?.focused_block_id) {
          void appStore.splitPane(e.shiftKey ? 'vertical' : 'horizontal', win.focused_block_id)
        } else {
          void appStore.launchTerminal({ split: e.shiftKey ? 'down' : 'right' })
        }
        appStore.setMainView('workspace')
        return
      }
      if (mod && e.shiftKey && e.key === 'Enter') {
        e.preventDefault()
        void appStore.toggleZoomBlock()
        return
      }
      if (mod && !e.shiftKey && !e.altKey && key === 'w') {
        const snap = appStore.getSnapshot()
        const sv = getActiveSessionView(snap.model)
        const win = getActiveWindowView(snap.model)
        if (sv && win?.focused_block_id) {
          e.preventDefault()
          void appStore.closeBlock(sv.session_id, win.focused_block_id, true)
          return
        }
      }
      if (mod && e.shiftKey && !e.altKey && key === 'z') {
        e.preventDefault()
        void appStore.undoClose()
        return
      }
      if (mod && !e.shiftKey && !e.altKey && key === 't') {
        const snap = appStore.getSnapshot()
        if (snap.v21Ready || snap.model.sessions.length > 0) {
          e.preventDefault()
          void appStore.createWindow()
          return
        }
      }
      if (mod && !e.shiftKey && key === 'b') {
        e.preventDefault()
        appStore.toggleSidebar()
        return
      }
      if (mod && e.altKey && !e.shiftKey) {
        if (e.key === 'ArrowLeft') { e.preventDefault(); void appStore.focusPaneDirection('left'); return }
        if (e.key === 'ArrowRight') { e.preventDefault(); void appStore.focusPaneDirection('right'); return }
        if (e.key === 'ArrowUp') { e.preventDefault(); void appStore.focusPaneDirection('up'); return }
        if (e.key === 'ArrowDown') { e.preventDefault(); void appStore.focusPaneDirection('down'); return }
      }
      if (mod && !e.altKey && (e.key === '[' || e.key === '{')) {
        e.preventDefault()
        if (e.shiftKey) void appStore.focusPreviousWindow()
        else void appStore.focusPreviousPane()
        return
      }
      if (mod && !e.altKey && (e.key === ']' || e.key === '}')) {
        e.preventDefault()
        if (e.shiftKey) void appStore.focusNextWindow()
        else void appStore.focusNextPane()
        return
      }
      if (e.altKey && !mod && e.key === 'ArrowLeft') {
        e.preventDefault()
        appStore.navigateBack()
        return
      }
      if (e.altKey && !mod && e.key === 'ArrowRight') {
        e.preventDefault()
        appStore.navigateForward()
      }
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [state.authenticated])

  const handleInstallPwa = useCallback(async () => {
    if (!installPrompt) return
    try {
      await installPrompt.prompt()
      if ((await installPrompt.userChoice).outcome === 'accepted') {
        setInstallPrompt(null)
        toast.success(t('app.pwaInstallStarted'))
      }
    } catch {
      /* ignored */
    }
  }, [installPrompt, t])

  const renderFiles = useCallback(
    (tab: Extract<PaneTab, { kind: 'files' }>, onConfigChange?: (cfg: PanelConfig) => void) => (
      <FilesView
        key={tab.id}
        nodeIp={tab.node_ip}
        initialPath={tab.path || tab.root || '~'}
        initialSelectedFile={tab.selectedFile}
        onPathChange={
          onConfigChange
            ? (path, selectedFile) =>
                onConfigChange({
                  path,
                  selected_file: selectedFile,
                  ...(tab.node_ip ? { node_ip: tab.node_ip } : {}),
                })
            : undefined
        }
      />
    ),
    [],
  )

  const renderBrowser = useCallback(
    (
      tab: Extract<PaneTab, { kind: 'browser' }>,
      onConfigChange?: (cfg: PanelConfig) => void,
      blockId?: string,
    ) => (
      <BrowserView
        key={tab.id}
        initialUrl={tab.url}
        nodeIp={tab.node_ip}
        blockId={blockId}
        onUrlChange={
          onConfigChange
            ? (url) =>
                onConfigChange({
                  url,
                  ...(tab.node_ip ? { node_ip: tab.node_ip } : {}),
                })
            : undefined
        }
      />
    ),
    [],
  )

  const sessions = state.roster?.sessions ?? []
  const needsYou = useMemo(
    () =>
      sessions.some((s) => s.state === 'waiting') ||
      state.activities.some((a) => a.state === 'blocked' || a.state === 'error'),
    [sessions, state.activities],
  )
  const doneSomewhere = useMemo(() => sessions.some((s) => s.state === 'done'), [sessions])
  const health = wsHealthMeta(
    state.wsState,
    state.rttMs,
    state.model.serverStatus?.version || state.roster?.version,
    lang,
  )

  if (!state.ready) {
    return (
      <div className="bg-[var(--app-canvas)] text-foreground flex h-dvh w-full flex-col items-center justify-center gap-3">
        <BrandMark animate="loop" className="size-9 text-[var(--claude)]" />
        <span className="text-muted-foreground text-xs tracking-wide">{t('app.waking')}</span>
      </div>
    )
  }

  if (!state.authenticated) {
    return (
      <>
        <ConnectScreen />
        <Toaster position="bottom-right" theme={state.prefs.theme} richColors />
      </>
    )
  }

  const globalDialogs = (
    <>
      <CommandPalette
        open={paletteOpen}
        onClose={() => setPaletteOpen(false)}
        onOpenHosts={() => setHostsOpen(true)}
        onOpenPair={() => setPairOpen(true)}
        onOpenSettings={() => setSettingsOpen(true)}
      />
      <HostManagerModal open={hostsOpen} onClose={() => setHostsOpen(false)} />
      <PairHostModal open={pairOpen} onClose={() => setPairOpen(false)} />
      <SettingsModal
        open={settingsOpen}
        onClose={() => setSettingsOpen(false)}
        installPrompt={installPrompt}
        onInstallPwa={() => void handleInstallPwa()}
        onOpenPair={() => {
          setSettingsOpen(false)
          setPairOpen(true)
        }}
      />
      <ShareModal session={shareSession} onClose={() => setShareSession(null)} />

      {uiPrompt && (
        <div
          className="fixed inset-0 z-50 flex items-center justify-center bg-black/60 p-4 backdrop-blur-xs"
          onMouseDown={(e) => {
            if (e.target === e.currentTarget) {
              void koreRpc.clientReply(uiPrompt.id, { ok: false }).catch(() => undefined)
              setUiPrompt(null)
            }
          }}
        >
          <form
            onSubmit={(e) => {
              e.preventDefault()
              const payload =
                uiPrompt.kind === 'input' ? { ok: true, value: uiPromptValue } : { ok: true }
              void koreRpc.clientReply(uiPrompt.id, payload).catch(() => undefined)
              setUiPrompt(null)
            }}
            onKeyDown={(e) => {
              if (e.key === 'Escape') {
                e.preventDefault()
                void koreRpc.clientReply(uiPrompt.id, { ok: false }).catch(() => undefined)
                setUiPrompt(null)
              }
            }}
            className="border-border bg-popover text-popover-foreground w-full max-w-sm space-y-3 rounded-2xl border p-5 shadow-2xl"
          >
            <div className="flex items-start justify-between gap-2">
              <div className="flex items-center gap-2 text-sm font-semibold">
                <ExternalLink className="size-4 shrink-0 text-[var(--claude)]" />
                <span>{uiPrompt.title}</span>
              </div>
              <button
                type="button"
                onClick={() => {
                  void koreRpc.clientReply(uiPrompt.id, { ok: false }).catch(() => undefined)
                  setUiPrompt(null)
                }}
                aria-label={t('app.close')}
                className="text-muted-foreground hover:text-foreground rounded p-1 transition-colors cursor-pointer"
              >
                <X className="size-4" />
              </button>
            </div>
            {uiPrompt.message && (
              <p className="text-muted-foreground text-xs leading-relaxed whitespace-pre-wrap break-words">
                {uiPrompt.message}
              </p>
            )}
            {uiPrompt.kind === 'input' && (
              <input
                type="text"
                autoFocus
                value={uiPromptValue}
                onChange={(e) => setUiPromptValue(e.target.value)}
                placeholder={uiPrompt.placeholder || t('app.inputPlaceholder')}
                aria-label={uiPrompt.title}
                className="border-border bg-background text-foreground placeholder:text-muted-foreground/65 focus:border-foreground/30 h-9 w-full rounded-lg border px-3 text-xs outline-none transition-colors"
              />
            )}
            <div className="flex justify-end gap-2 pt-1">
              {(uiPrompt.kind === 'confirm' || uiPrompt.kind === 'input') && (
                <button
                  type="button"
                  onClick={() => {
                    void koreRpc.clientReply(uiPrompt.id, { ok: false }).catch(() => undefined)
                    setUiPrompt(null)
                  }}
                  className="border-border hover:bg-accent h-8 rounded-lg border px-3 text-xs transition-colors cursor-pointer"
                >
                  {t('app.cancel')}
                </button>
              )}
              <button
                type="submit"
                autoFocus={uiPrompt.kind !== 'input'}
                className="bg-primary text-primary-foreground hover:bg-primary/90 h-8 rounded-lg px-3.5 text-xs font-medium transition-colors cursor-pointer"
              >
                {t('app.confirm')}
              </button>
            </div>
          </form>
        </div>
      )}

      <Toaster position="bottom-right" theme={state.prefs.theme} richColors />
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
        <div className="bg-[var(--app-canvas)] text-foreground fixed inset-0 flex h-dvh flex-col overflow-hidden">
          <main className="relative min-h-0 flex-1 overflow-hidden">
            {state.mainView === 'overview' ? (
              mobileHomeTab === 'overview' ? (
                <OverviewView
                  mobile
                  onSwitchToProjects={() => setMobileHomeTab('projects')}
                />
              ) : (
                <Sidebar
                  mobile
                  mobileHome
                  onOpenOverview={() => setMobileHomeTab('overview')}
                  onOpenPalette={() => setPaletteOpen(true)}
                  onOpenHosts={() => setHostsOpen(true)}
                  onOpenSettings={() => setSettingsOpen(true)}
                  onOpenShare={(s) => setShareSession(s)}
                />
              )
            ) : (
              <SplitStage
                mobile
                sidebarOpen={false}
                mobileHasAlert={mobileHasAlert}
                onOpenMobileMenu={() => setMobileMenuOpen(true)}
                onOpenSettings={() => setSettingsOpen(true)}
                onOpenShare={(s) => setShareSession(s)}
                renderFiles={renderFiles}
                renderBrowser={renderBrowser}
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
                aria-label={t('app.navMenu')}
                className="relative flex h-full w-[min(304px,calc(100vw-52px))] shadow-2xl"
              >
                <Sidebar
                  mobile
                  onAfterSelect={() => setMobileMenuOpen(false)}
                  onOpenOverview={() => {
                    setMobileHomeTab('overview')
                    appStore.setMainView('overview')
                    setMobileMenuOpen(false)
                  }}
                  onOpenPalette={() => {
                    setMobileMenuOpen(false)
                    setPaletteOpen(true)
                  }}
                  onOpenHosts={() => {
                    setMobileMenuOpen(false)
                    setHostsOpen(true)
                  }}
                  onOpenSettings={() => {
                    setMobileMenuOpen(false)
                    setSettingsOpen(true)
                  }}
                  onOpenShare={(s) => {
                    setMobileMenuOpen(false)
                    setShareSession(s)
                  }}
                />
                <button
                  type="button"
                  onClick={() => setMobileMenuOpen(false)}
                  aria-label={t('app.closeMenu')}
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

  // Desktop Shell — 1:1 Antigravity Onyx layout (NO AppTopBar)
  return (
    <>
      <div className="bg-[var(--app-canvas)] text-foreground relative flex h-dvh w-screen flex-row overflow-hidden">
        {!state.sidebarCollapsed && (
          <div className="flex h-full shrink-0">
            <Sidebar
              mobile={false}
              onOpenPalette={() => setPaletteOpen(true)}
              onOpenHosts={() => setHostsOpen(true)}
              onOpenSettings={() => setSettingsOpen(true)}
              onOpenShare={(s) => setShareSession(s)}
            />
          </div>
        )}

        {state.sidebarCollapsed && (
          <div className="fixed top-[4px] left-2.5 z-[25] flex h-8 items-center gap-1">
            <button
              type="button"
              onClick={() => appStore.toggleSidebar()}
              title={t('app.expandSidebar')}
              aria-label={t('app.expandSidebar')}
              className="text-muted-foreground hover:bg-[var(--worktree-sidebar-accent)] hover:text-foreground flex size-8 items-center justify-center rounded-lg transition-colors cursor-pointer"
            >
              <PanelLeft className="size-4" />
            </button>
            {state.mainView === 'workspace' && (
              <button
                type="button"
                onClick={() => appStore.setMainView('overview')}
                title={t('app.overview')}
                aria-label={t('app.overview')}
                className="text-muted-foreground hover:bg-[var(--worktree-sidebar-accent)] hover:text-foreground relative flex size-8 items-center justify-center rounded-lg transition-colors cursor-pointer"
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
            )}
          </div>
        )}

        <main className="relative flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden">
          {state.mainView === 'overview' ? (
            <>
              <header
                className={cn(
                  'flex h-[var(--chrome-header-h)] shrink-0 items-center justify-between bg-transparent pr-3 select-none',
                  !state.sidebarCollapsed ? 'pl-2' : 'pl-[52px]',
                )}
              >
                <div className="flex items-center gap-2">
                  <BrandMark className="size-4 shrink-0 text-[var(--claude)]" />
                  <span className="text-foreground text-[13.5px] font-medium">{t('app.clusterOverview')}</span>
                </div>
                <div className="flex items-center gap-1.5">
                  <button
                    type="button"
                    onClick={() => setPaletteOpen(true)}
                    title={t('app.commandPalette')}
                    aria-label={t('app.openCommandPalette')}
                    className="text-muted-foreground hover:bg-accent hover:text-foreground border-border/60 inline-flex h-7 items-center gap-1.5 rounded-full border px-2.5 text-xs transition-colors cursor-pointer"
                  >
                    <Search className="size-3.5" />
                    <span className="font-mono text-[11px]">⌘K</span>
                  </button>
                  <button
                    type="button"
                    onClick={() => setSettingsOpen(true)}
                    title={health.title}
                    aria-label={health.title}
                    className="text-muted-foreground hover:bg-accent hover:text-foreground inline-flex h-7 items-center gap-1.5 rounded-full px-2.5 font-mono text-[11.5px] tabular-nums transition-colors"
                  >
                    <span className={cn('size-1.5 shrink-0 rounded-full', health.dotClass)} aria-hidden />
                    <span>{health.label}</span>
                  </button>
                </div>
              </header>
              <div
                className={cn(
                  'agy-inset-card bg-card relative mr-2 mb-2 min-h-0 flex-1 overflow-hidden rounded-[12px]',
                  state.sidebarCollapsed && 'ml-2',
                )}
              >
                <OverviewView />
              </div>
            </>
          ) : (
            <SplitStage
              mobile={false}
              sidebarOpen={!state.sidebarCollapsed}
              onOpenShare={(s) => setShareSession(s)}
              renderFiles={renderFiles}
              renderBrowser={renderBrowser}
            />
          )}
        </main>
      </div>
      {globalDialogs}
    </>
  )
}

export default App
