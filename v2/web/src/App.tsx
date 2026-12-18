import { useCallback, useEffect, useState } from 'react'
import { ExternalLink, FolderKanban, LayoutGrid, Terminal, X } from 'lucide-react'
import { Toaster, toast } from 'sonner'
import { BrandMark } from '@/components/icons/BrandMark'
import { AppTopBar } from '@/components/shell/AppTopBar'
import { CommandPalette } from '@/components/shell/CommandPalette'
import { Sidebar } from '@/components/shell/Sidebar'
import { SplitStage } from '@/components/stage/SplitStage'
import { appStore, useAppStore } from '@/core/store'
import type { PaneTab, SessionBlock } from '@/core/types'
import { koreWs } from '@/core/ws'
import { BrowserView } from '@/views/BrowserView'
import { ConnectScreen } from '@/views/ConnectScreen'
import { FilesView } from '@/views/FilesView'
import { HostManagerModal } from '@/views/HostManagerModal'
import { OverviewView } from '@/views/OverviewView'
import { SettingsModal } from '@/views/SettingsModal'
import { ShareModal } from '@/views/ShareModal'
import { ShareView } from '@/views/ShareView'
import type { BeforeInstallPromptEvent } from '@/views/viewUtils'

interface UiPromptState { id: string; title: string; message: string; kind: 'info' | 'confirm' | 'input' }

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
  const mobile = useIsMobile()
  const [paletteOpen, setPaletteOpen] = useState(false)
  const [hostsOpen, setHostsOpen] = useState(false)
  const [settingsOpen, setSettingsOpen] = useState(false)
  const [shareSession, setShareSession] = useState<SessionBlock | null>(null)
  const [uiPrompt, setUiPrompt] = useState<UiPromptState | null>(null)
  const [installPrompt, setInstallPrompt] = useState<BeforeInstallPromptEvent | null>(null)

  useEffect(() => { void appStore.bootstrap() }, [])

  useEffect(() => {
    document.documentElement.classList.toggle('light', state.prefs.theme === 'light')
  }, [state.prefs.theme])

  useEffect(() => {
    const onBeforeInstall = (e: Event) => { e.preventDefault(); setInstallPrompt(e as BeforeInstallPromptEvent) }
    const onInstalled = () => setInstallPrompt(null)
    window.addEventListener('beforeinstallprompt', onBeforeInstall)
    window.addEventListener('appinstalled', onInstalled)
    return () => {
      window.removeEventListener('beforeinstallprompt', onBeforeInstall)
      window.removeEventListener('appinstalled', onInstalled)
    }
  }, [])

  useEffect(() => {
    return koreWs.onControl((msg) => {
      if (msg.t === 'ui_prompt') {
        const kind = msg.kind === 'confirm' || msg.kind === 'input' ? msg.kind : 'info'
        setUiPrompt({
          id: typeof msg.id === 'string' ? msg.id : String(Date.now()),
          title: typeof msg.title === 'string' && msg.title ? msg.title : 'Kore 提示',
          message: typeof msg.message === 'string' ? msg.message : '',
          kind,
        })
      } else if (msg.t === 'open_url' && typeof msg.url === 'string' && msg.url.trim()) {
        const url = msg.url.trim()
        toast(url, {
          description: '收到远程打开链接请求',
          duration: 10_000,
          action: { label: '打开链接', onClick: () => window.open(url, '_blank', 'noopener,noreferrer') },
        })
      }
    })
  }, [])

  useEffect(() => {
    if (!state.authenticated) return
    const onKeyDown = (e: KeyboardEvent) => {
      const mod = e.metaKey || e.ctrlKey
      if (mod && e.key.toLowerCase() === 'k') { e.preventDefault(); setPaletteOpen((v) => !v); return }
      if (mod && e.key === '\\') {
        e.preventDefault()
        void appStore.launchTerminal({ split: e.shiftKey ? 'down' : 'right' })
        appStore.setMainView('workspace')
        return
      }
      if (mod && !e.shiftKey && e.key.toLowerCase() === 'b') { e.preventDefault(); appStore.toggleSidebar(); return }
      if (e.altKey && !mod && e.key === 'ArrowLeft') { e.preventDefault(); appStore.navigateBack(); return }
      if (e.altKey && !mod && e.key === 'ArrowRight') { e.preventDefault(); appStore.navigateForward() }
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
        toast.success('已开始安装 Kore 应用')
      }
    } catch { /* ignored */ }
  }, [installPrompt])

  const renderFiles = useCallback(
    (tab: Extract<PaneTab, { kind: 'files' }>) => (
      <FilesView key={`${tab.id}:${tab.node_ip}:${tab.path}`} nodeIp={tab.node_ip} initialPath={tab.path || tab.root || '~'} initialSelectedFile={tab.selectedFile} />
    ),
    [],
  )

  const renderBrowser = useCallback(
    (tab: Extract<PaneTab, { kind: 'browser' }>) => (
      <BrowserView key={`${tab.id}:${tab.url}`} initialUrl={tab.url} nodeIp={tab.node_ip} />
    ),
    [],
  )

  if (!state.ready) {
    return (
      <div className="h-dvh w-full bg-[var(--bg-canvas)] text-[var(--text)] flex flex-col items-center justify-center gap-3">
        <BrandMark animate="loop" className="w-9 h-9 text-[var(--brand)]" />
        <span className="text-xs text-[var(--text-muted)] tracking-wide">正在唤醒 Kore…</span>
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

  const waitingCount = (state.roster?.sessions ?? []).filter((s) => s.state === 'waiting').length

  return (
    <div className="h-dvh w-full flex flex-col bg-[var(--bg-canvas)] text-[var(--text)] overflow-hidden">
      <AppTopBar mobile={mobile} onOpenPalette={() => setPaletteOpen(true)} onOpenHosts={() => setHostsOpen(true)} onOpenSettings={() => setSettingsOpen(true)} />

      {mobile ? (
        <>
          <main className="flex-1 min-h-0 overflow-hidden relative">
            {state.mobileTab === 'projects' && <Sidebar mobile onOpenHosts={() => setHostsOpen(true)} onOpenSettings={() => setSettingsOpen(true)} onOpenShare={(s) => setShareSession(s)} />}
            {state.mobileTab === 'stage' && <SplitStage mobile onOpenShare={(s) => setShareSession(s)} renderFiles={renderFiles} renderBrowser={renderBrowser} />}
            {state.mobileTab === 'overview' && <OverviewView />}
          </main>
          <nav aria-label="主导航" className="shrink-0 border-t border-[var(--border)] bg-[var(--bg-rail)] pb-[env(safe-area-inset-bottom)]">
            <div className="h-12 grid grid-cols-3">
              {([
                { id: 'projects', label: '项目', Icon: FolderKanban, badge: waitingCount },
                { id: 'stage', label: '终端', Icon: Terminal, badge: 0 },
                { id: 'overview', label: '总览', Icon: LayoutGrid, badge: 0 },
              ] as const).map(({ id, label, Icon, badge }) => (
                <button
                  key={id}
                  type="button"
                  onClick={() => {
                    appStore.setMobileTab(id)
                    if (id === 'overview') appStore.setMainView('overview')
                    else if (id === 'stage') appStore.setMainView('workspace')
                  }}
                  className={`flex flex-col items-center justify-center gap-0.5 text-[11px] cursor-pointer ${state.mobileTab === id ? 'text-[var(--brand)] font-medium' : 'text-[var(--text-muted)]'}`}
                >
                  <div className="relative">
                    <Icon className="w-4 h-4" />
                    {badge > 0 && (
                      <span className="absolute -top-1 -right-2 min-w-[14px] h-[14px] px-1 rounded-full bg-[var(--warn)] text-[9px] text-black font-bold flex items-center justify-center">
                        {badge}
                      </span>
                    )}
                  </div>
                  <span>{label}</span>
                </button>
              ))}
            </div>
          </nav>
        </>
      ) : (
        <div className="flex-1 min-h-0 flex overflow-hidden">
          {!state.sidebarCollapsed && <Sidebar mobile={false} onOpenHosts={() => setHostsOpen(true)} onOpenSettings={() => setSettingsOpen(true)} onOpenShare={(s) => setShareSession(s)} />}
          <main className="flex-1 min-w-0 min-h-0 overflow-hidden relative">
            {state.mainView === 'overview' ? <OverviewView /> : <SplitStage mobile={false} onOpenShare={(s) => setShareSession(s)} renderFiles={renderFiles} renderBrowser={renderBrowser} />}
          </main>
        </div>
      )}

      <CommandPalette open={paletteOpen} onClose={() => setPaletteOpen(false)} onOpenHosts={() => setHostsOpen(true)} onOpenSettings={() => setSettingsOpen(true)} />
      <HostManagerModal open={hostsOpen} onClose={() => setHostsOpen(false)} />
      <SettingsModal open={settingsOpen} onClose={() => setSettingsOpen(false)} installPrompt={installPrompt} onInstallPwa={() => void handleInstallPwa()} />
      <ShareModal session={shareSession} onClose={() => setShareSession(null)} />

      {uiPrompt && (
        <div className="fixed inset-0 z-50 bg-black/60 backdrop-blur-xs flex items-center justify-center p-4" onMouseDown={(e) => e.target === e.currentTarget && setUiPrompt(null)}>
          <div className="w-full max-w-sm rounded-2xl border border-[var(--border)] bg-[var(--bg-elevated)] p-5 shadow-2xl space-y-3">
            <div className="flex items-start justify-between gap-2">
              <div className="text-sm font-semibold flex items-center gap-2"><ExternalLink className="w-4 h-4 text-[var(--brand)] shrink-0" /> {uiPrompt.title}</div>
              <button type="button" onClick={() => setUiPrompt(null)} className="p-1 text-[var(--text-muted)] hover:text-[var(--text)] cursor-pointer"><X className="w-4 h-4" /></button>
            </div>
            {uiPrompt.message && <p className="text-xs text-[var(--text-muted)] whitespace-pre-wrap break-words leading-relaxed">{uiPrompt.message}</p>}
            <div className="flex justify-end gap-2 pt-1">
              {uiPrompt.kind === 'confirm' && (
                <button type="button" onClick={() => { koreWs.sendJson({ t: 'ui_prompt_reply', id: uiPrompt.id, ok: false }); setUiPrompt(null) }} className="h-8 px-3 rounded-lg border border-[var(--border)] hover:bg-[var(--bg-hover)] text-xs cursor-pointer">
                  取消
                </button>
              )}
              <button type="button" onClick={() => { koreWs.sendJson({ t: 'ui_prompt_reply', id: uiPrompt.id, ok: true }); setUiPrompt(null) }} className="h-8 px-3.5 rounded-lg bg-[var(--brand)] hover:brightness-110 text-white text-xs font-medium cursor-pointer">
                确定
              </button>
            </div>
          </div>
        </div>
      )}

      <Toaster position="bottom-right" theme={state.prefs.theme} richColors />
    </div>
  )
}

export default App
