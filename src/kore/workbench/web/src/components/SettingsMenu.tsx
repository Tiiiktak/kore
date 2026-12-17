import { useEffect } from 'react'
import {
  Bell,
  Bot,
  Globe,
  Keyboard,
  Palette,
  Server,
  Settings,
  Terminal,
  X,
} from 'lucide-react'
import { AgentProfilesSettings } from '@/components/AgentProfilesSettings'
import { Hint } from '@/components/Hint'
import { RemoteAccessSettings } from '@/components/RemoteAccessSettings'
import { AppearanceTab } from '@/components/settings/AppearanceTab'
import { NotificationsTab } from '@/components/settings/NotificationsTab'
import { ShortcutsTab } from '@/components/settings/ShortcutsTab'
import { TerminalTab } from '@/components/settings/TerminalTab'
import { SystemUpgradeSection } from '@/components/SystemDialog'
import { Dialog, DialogContent, DialogDescription, DialogTitle } from '@/components/ui/dialog'
import { useIsMobile } from '@/hooks/useIsMobile'
import { useRosterCtx } from '@/lib/roster-context'
import { openSettings, setUi, useUi, type SettingsTab } from '@/lib/ui'
import { cn } from '@/lib/utils'

const TABS: Array<{ id: SettingsTab; label: string; icon: typeof Palette }> = [
  { id: 'appearance', label: '外观', icon: Palette },
  { id: 'agents', label: 'Agent', icon: Bot },
  { id: 'terminal', label: '终端', icon: Terminal },
  { id: 'notifications', label: '通知', icon: Bell },
  { id: 'remote', label: '远程访问', icon: Globe },
  { id: 'shortcuts', label: '快捷键', icon: Keyboard },
  { id: 'system', label: '系统', icon: Server },
]

export function SettingsMenu({
  placement = 'footer',
  hintSide = 'bottom',
}: {
  placement?: 'footer' | 'topbar'
  hintSide?: 'top' | 'bottom' | 'left' | 'right'
}) {
  return placement === 'footer' ? (
    <button
      type="button"
      aria-label="设置"
      onClick={() => openSettings()}
      className="text-muted-foreground hover:bg-[var(--worktree-sidebar-accent)] hover:text-foreground inline-flex h-8 shrink-0 items-center gap-1.5 rounded-lg px-2 text-[13px] font-normal transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
    >
      <Settings className="size-4 shrink-0" />
      <span>设置</span>
    </button>
  ) : (
    <Hint label="设置" side={hintSide}>
      <button
        type="button"
        onClick={() => openSettings()}
        className="text-muted-foreground hover:bg-accent hover:text-foreground flex size-9 shrink-0 items-center justify-center rounded-xl transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
        aria-label="设置"
      >
        <Settings className="size-[18px]" strokeWidth={1.85} />
      </button>
    </Hint>
  )
}

export const SettingsTrigger = SettingsMenu

export function SettingsDialog() {
  const { roster } = useRosterCtx()
  const mobile = useIsMobile()
  const { settingsOpen: open, settingsTab: tab } = useUi()
  const setOpen = (v: boolean) => setUi({ settingsOpen: v })
  const setTab = (next: SettingsTab) => setUi({ settingsTab: next })

  useEffect(() => {
    if (!open || !mobile) return
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') setUi({ settingsOpen: false })
    }
    document.addEventListener('keydown', onKey)
    return () => document.removeEventListener('keydown', onKey)
  }, [open, mobile])

  const onTabNavKeyDown = (
    e: React.KeyboardEvent<HTMLElement>,
    orientation: 'horizontal' | 'vertical',
  ) => {
    const prevKey = orientation === 'vertical' ? 'ArrowUp' : 'ArrowLeft'
    const nextKey = orientation === 'vertical' ? 'ArrowDown' : 'ArrowRight'
    if (e.key !== prevKey && e.key !== nextKey && e.key !== 'Home' && e.key !== 'End') return
    e.preventDefault()
    const idx = TABS.findIndex((t) => t.id === tab)
    let nextIdx = idx
    if (e.key === nextKey) nextIdx = (idx + 1) % TABS.length
    else if (e.key === prevKey) nextIdx = (idx - 1 + TABS.length) % TABS.length
    else if (e.key === 'Home') nextIdx = 0
    else if (e.key === 'End') nextIdx = TABS.length - 1
    setTab(TABS[nextIdx].id)
  }

  const activeSectionNode = (
    <>
      {tab === 'appearance' && <AppearanceTab />}
      {tab === 'agents' && <AgentProfilesSettings />}
      {tab === 'terminal' && <TerminalTab open={open} />}
      {tab === 'notifications' && <NotificationsTab />}
      {tab === 'remote' && <RemoteAccessSettings />}
      {tab === 'shortcuts' && <ShortcutsTab active={open && tab === 'shortcuts'} />}
      {tab === 'system' && <SystemUpgradeSection open={open} />}
    </>
  )

  const compactCategoryBar = (
    <div
      role="tablist"
      aria-label="设置分类"
      aria-orientation="horizontal"
      onKeyDown={(e) => onTabNavKeyDown(e, 'horizontal')}
      className="flex shrink-0 items-center gap-1.5 overflow-x-auto border-b border-border/60 bg-foreground/[0.02] px-4 py-2 [scrollbar-width:none] [&::-webkit-scrollbar]:hidden md:hidden"
    >
      {TABS.map(({ id, label, icon: Icon }) => {
        const active = tab === id
        return (
          <button
            key={id}
            type="button"
            role="tab"
            aria-selected={active}
            tabIndex={active ? 0 : -1}
            onClick={() => setTab(id)}
            className={cn(
              'inline-flex h-8 shrink-0 items-center gap-1.5 rounded-full px-3 text-xs font-medium whitespace-nowrap transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring',
              active
                ? 'bg-foreground text-background'
                : 'text-muted-foreground hover:bg-foreground/[0.06] hover:text-foreground',
            )}
          >
            <Icon className="size-3.5 shrink-0" />
            <span>{label}</span>
          </button>
        )
      })}
    </div>
  )

  return (
    <>
      {!mobile && (
        <Dialog open={open} onOpenChange={setOpen}>
          <DialogContent
            showCloseButton={false}
            className="w-[min(780px,calc(100vw-16px))] max-w-[min(780px,calc(100vw-16px))] gap-0 overflow-hidden rounded-[20px] p-0 sm:max-w-[min(780px,calc(100vw-16px))]"
          >
            <DialogTitle className="sr-only">设置</DialogTitle>
            <DialogDescription className="sr-only">
              配置 Kore 外观主题、Agent、终端、通知、远程访问、快捷键与系统选项
            </DialogDescription>
            <div className="flex h-[min(620px,90dvh)] min-h-0">
              <div className="bg-muted/35 border-border/60 hidden w-44 shrink-0 flex-col border-r p-3 md:flex">
                <div className="mb-2 px-2.5 pt-1 text-[13px] font-semibold text-foreground">设置</div>
                <nav
                  role="tablist"
                  aria-label="设置分类"
                  aria-orientation="vertical"
                  onKeyDown={(e) => onTabNavKeyDown(e, 'vertical')}
                  className="flex flex-col gap-0.5"
                >
                  {TABS.map(({ id, label, icon: Icon }) => {
                    const active = tab === id
                    return (
                      <button
                        key={id}
                        type="button"
                        role="tab"
                        aria-selected={active}
                        tabIndex={active ? 0 : -1}
                        onClick={() => setTab(id)}
                        className={cn(
                          'flex h-8.5 items-center gap-2.5 rounded-[10px] px-2.5 text-[13px] transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring',
                          active
                            ? 'bg-foreground/[0.08] font-medium text-foreground'
                            : 'text-muted-foreground hover:bg-foreground/[0.04] hover:text-foreground',
                        )}
                      >
                        <Icon className="size-4 shrink-0" />
                        <span>{label}</span>
                      </button>
                    )
                  })}
                </nav>
                <div className="mt-auto px-2.5 pb-1 font-mono text-[11px] text-muted-foreground/70">
                  kore {roster?.version ? `v${roster.version.replace(/^v/, '')}` : ''}
                </div>
              </div>

              <div className="flex min-w-0 flex-1 flex-col">
                <div className="border-border/50 flex h-12 shrink-0 items-center justify-between border-b px-5">
                  <span className="text-[14px] font-semibold text-foreground">
                    {TABS.find((t) => t.id === tab)?.label}
                  </span>
                  <button
                    type="button"
                    onClick={() => setOpen(false)}
                    aria-label="关闭设置"
                    className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground flex size-7 items-center justify-center rounded-full transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
                  >
                    <X className="size-4" />
                  </button>
                </div>
                {compactCategoryBar}
                <div className="scrollbar-sleek min-h-0 min-w-0 flex-1 overflow-x-hidden overflow-y-auto p-5 pb-6">
                  {activeSectionNode}
                </div>
              </div>
            </div>
          </DialogContent>
        </Dialog>
      )}

      {mobile && open && (
        <div
          data-overlay-modal="true"
          className="fixed inset-0 z-50 flex items-end bg-black/60 backdrop-blur-[2px]"
          onPointerDown={(e) => {
            if (e.target === e.currentTarget) setOpen(false)
          }}
        >
          <div
            role="dialog"
            aria-modal="true"
            aria-label="设置"
            className="sheet-slide-up safe-bottom border-border/80 bg-popover flex max-h-[88dvh] w-full flex-col overflow-hidden rounded-t-[24px] border-t shadow-2xl"
          >
            <div className="flex shrink-0 justify-center pt-2.5 pb-1">
              <span className="bg-muted-foreground/30 h-1 w-10 rounded-full" aria-hidden />
            </div>

            <div className="border-border/50 flex shrink-0 items-center justify-between border-b px-5 py-2">
              <span className="text-[16px] font-semibold text-foreground">设置</span>
              <button
                type="button"
                onClick={() => setOpen(false)}
                aria-label="关闭设置"
                className="text-muted-foreground hover:bg-accent hover:text-foreground flex size-10 items-center justify-center rounded-full transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
              >
                <X className="size-4.5" />
              </button>
            </div>

            {compactCategoryBar}

            <div className="scrollbar-sleek flex min-h-0 flex-1 flex-col overflow-x-hidden overflow-y-auto px-5 py-4 pb-6">
              {activeSectionNode}
            </div>
          </div>
        </div>
      )}
    </>
  )
}
