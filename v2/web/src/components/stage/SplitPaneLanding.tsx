import { useState } from 'react'
import {
  ArrowLeft,
  FolderOpen,
  Globe,
  Loader2,
  Menu,
  Plus,
  Terminal,
} from 'lucide-react'
import { appStore, useAppStore } from '@/core/store'
import { useI18n } from '@/core/useI18n'
import { cn } from '@/core/utils'
import { StatusDot, isSignalState } from '@/components/icons/StatusDot'
import { NewTerminalPopover } from '@/components/shell/NewTerminalPopover'
import {
  basenameOf,
  effectiveSessionState,
  humanSessionTitle,
} from '@/components/shell/helpers'

export function SplitPaneLanding({
  mobile,
  onOpenMobileMenu,
  reserveLeftSpacer,
}: {
  mobile: boolean
  onOpenMobileMenu?: () => void
  reserveLeftSpacer: boolean
}) {
  const snap = useAppStore()
  const { t } = useI18n()
  const [spawning, setSpawning] = useState(false)
  const [newOpen, setNewOpen] = useState(false)

  const nodes = snap.roster?.nodes ?? []
  const sessions = snap.roster?.sessions ?? []
  const defaultNodeIp =
    snap.prefs.defaultNodeIp ||
    nodes.find((n) => n.self)?.node_ip ||
    nodes[0]?.node_ip ||
    ''
  const defaultCwd = snap.prefs.defaultCwd || '~'

  const handleQuickTerm = async () => {
    setSpawning(true)
    try {
      await appStore.launchTerminal({ node_ip: defaultNodeIp || undefined, cwd: defaultCwd })
    } finally {
      setSpawning(false)
    }
  }

  return (
    <div className="relative flex min-h-0 flex-1 flex-col overflow-hidden">
      {mobile ? (
        <header className="safe-top border-border/60 bg-background/95 text-foreground flex min-h-[52px] shrink-0 items-center justify-between border-b px-2 select-none">
          <button
            type="button"
            onClick={() => appStore.setMainView('overview')}
            aria-label={t('pane.backHome')}
            className="text-muted-foreground hover:bg-accent hover:text-foreground flex size-10 items-center justify-center rounded-xl transition-colors"
          >
            <ArrowLeft className="size-[19px]" />
          </button>
          <span className="text-[15.5px] font-medium">{t('landing.title')}</span>
          {onOpenMobileMenu ? (
            <button
              type="button"
              onClick={onOpenMobileMenu}
              aria-label={t('pane.openSidebar')}
              className="text-muted-foreground hover:bg-accent hover:text-foreground flex size-10 items-center justify-center rounded-xl transition-colors"
            >
              <Menu className="size-[18px]" />
            </button>
          ) : (
            <span className="size-10" />
          )}
        </header>
      ) : (
        <div
          className={cn(
            'flex h-[var(--chrome-header-h)] shrink-0 items-center bg-transparent pr-2 select-none',
            reserveLeftSpacer ? 'pl-[84px]' : 'pl-2',
          )}
        >
          <span className="text-muted-foreground/70 truncate text-[12.5px]">{t('landing.title')}</span>
        </div>
      )}

      <div
        className={cn(
          'relative flex min-h-0 flex-1 flex-col overflow-hidden bg-card',
          !mobile && 'agy-inset-card rounded-[10px]',
        )}
      >
        <div className="scrollbar-sleek flex min-h-0 flex-1 flex-col items-center overflow-y-auto px-5 py-8">
          <div className="min-h-2 shrink grow-0 basis-[10vh]" />
          <div className="border-border/65 bg-background/50 dark:border-white/[0.08] flex w-[min(468px,100%)] shrink-0 flex-col gap-4 rounded-[20px] border p-5 shadow-xs">
            <div>
              <div className="text-foreground text-[15px] font-semibold tracking-tight">{t('landing.title')}</div>
              <div className="text-muted-foreground mt-0.5 text-[12.5px]">
                {t('landing.subtitle')}
              </div>
            </div>

            <div className="grid grid-cols-3 gap-2.5">
              <button
                type="button"
                disabled={spawning}
                onClick={() => void handleQuickTerm()}
                className="bg-card hover:bg-accent/70 border-border/65 dark:border-white/[0.08] flex items-center gap-2.5 rounded-2xl border px-3 py-2.5 text-left transition-colors disabled:opacity-60 cursor-pointer"
              >
                <span className="bg-ok-bg text-ok flex size-8 shrink-0 items-center justify-center rounded-full">
                  {spawning ? <Loader2 className="size-4 animate-spin" /> : <Terminal className="size-4" />}
                </span>
                <span className="min-w-0">
                  <span className="text-foreground block text-[13.5px] font-medium">{t('flavor.terminal')}</span>
                  <span className="text-muted-foreground block truncate text-xs">
                    {spawning ? t('landing.starting') : `Shell · ${basenameOf(defaultCwd)}`}
                  </span>
                </span>
              </button>

              <button
                type="button"
                onClick={() => appStore.openBrowser('', { node_ip: defaultNodeIp || undefined })}
                className="bg-card hover:bg-accent/70 border-border/65 dark:border-white/[0.08] flex items-center gap-2.5 rounded-2xl border px-3 py-2.5 text-left transition-colors cursor-pointer"
              >
                <span className="bg-info-bg text-info flex size-8 shrink-0 items-center justify-center rounded-full">
                  <Globe className="size-4" />
                </span>
                <span className="min-w-0">
                  <span className="text-foreground block text-[13.5px] font-medium">{t('flavor.browser')}</span>
                  <span className="text-muted-foreground block truncate text-xs">{t('landing.browserSub')}</span>
                </span>
              </button>

              <button
                type="button"
                onClick={() => appStore.openFiles(defaultNodeIp, defaultCwd)}
                className="bg-card hover:bg-accent/70 border-border/65 dark:border-white/[0.08] flex items-center gap-2.5 rounded-2xl border px-3 py-2.5 text-left transition-colors cursor-pointer"
              >
                <span className="bg-brand-bg text-brand flex size-8 shrink-0 items-center justify-center rounded-full">
                  <FolderOpen className="size-4" />
                </span>
                <span className="min-w-0">
                  <span className="text-foreground block text-[13.5px] font-medium">{t('flavor.file')}</span>
                  <span className="text-muted-foreground block truncate text-xs">{t('landing.filesSub')}</span>
                </span>
              </button>
            </div>

            {sessions.length > 0 && (
              <div className="flex flex-col gap-1.5">
                <div className="text-muted-foreground px-1 text-xs font-medium">{t('landing.quickOpen')}</div>
                <div className="scrollbar-sleek flex max-h-[220px] flex-col gap-0.5 overflow-y-auto">
                  {sessions.slice(0, 12).map((s) => {
                    const effSt = effectiveSessionState(s)
                    return (
                      <button
                        key={`${s.node_ip}/${s.name}`}
                        type="button"
                        onClick={() => {
                          appStore.openSession(s)
                          appStore.markSeen(`${s.node_ip}/${s.name}`)
                        }}
                        className="hover:bg-accent/70 flex h-9 items-center gap-2 rounded-xl px-2.5 text-left transition-colors"
                      >
                        {isSignalState(effSt) ? (
                          <StatusDot state={effSt} />
                        ) : (
                          <Terminal className="text-muted-foreground/65 size-3.5 shrink-0" />
                        )}
                        <span className="text-foreground min-w-0 flex-1 truncate text-[13px]">
                          {humanSessionTitle(s, appStore.sessionTitle(s))}
                        </span>
                        <span className="text-muted-foreground shrink-0 text-xs">
                          {appStore.nodeLabel(s.node_ip)}
                        </span>
                      </button>
                    )
                  })}
                </div>
              </div>
            )}

            <button
              type="button"
              onClick={() => setNewOpen(true)}
              className="border-border/80 hover:bg-accent/70 text-muted-foreground hover:text-foreground flex h-9 items-center justify-center gap-1.5 rounded-full border border-dashed text-[13px] font-medium transition-colors"
            >
              <Plus className="size-4" />
              <span>{t('landing.newMore')}</span>
            </button>
          </div>
        </div>
      </div>

      <NewTerminalPopover
        open={newOpen}
        onClose={() => setNewOpen(false)}
        mobile={mobile}
        anchorClassName="fixed inset-0 z-50 flex items-center justify-center bg-black/45 p-3 backdrop-blur-xs"
      />
    </div>
  )
}
