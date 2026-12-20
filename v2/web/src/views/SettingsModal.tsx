import { useEffect, useState } from 'react'
import { Cloud, Keyboard, Palette, Server, Terminal, X } from 'lucide-react'
import type { I18nKey } from '@/core/i18n'
import { useAppStore } from '@/core/store'
import { useI18n } from '@/core/useI18n'
import { cn } from '@/core/utils'
import { SettingsTabContent, type SettingsTabId } from '@/views/SettingsTabs'
import type { BeforeInstallPromptEvent } from '@/views/viewUtils'

const TABS: Array<{ id: SettingsTabId; labelKey: I18nKey; icon: typeof Palette }> = [
  { id: 'appearance', labelKey: 'settings.tabAppearance', icon: Palette },
  { id: 'terminal', labelKey: 'settings.tabTerminal', icon: Terminal },
  { id: 'hosts', labelKey: 'settings.tabHosts', icon: Server },
  { id: 'sync', labelKey: 'settings.tabSync', icon: Cloud },
  { id: 'shortcuts', labelKey: 'settings.tabShortcuts', icon: Keyboard },
]

function useMobileQuery(): boolean {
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

export function SettingsModal({
  open,
  onClose,
  installPrompt,
  onInstallPwa,
  onOpenPair,
}: {
  open: boolean
  onClose: () => void
  installPrompt: BeforeInstallPromptEvent | null
  onInstallPwa: () => void
  onOpenPair?: () => void
}) {
  const { roster, model } = useAppStore()
  const { t } = useI18n()
  const mobile = useMobileQuery()
  const [tab, setTab] = useState<SettingsTabId>('appearance')
  const ver = (model.serverStatus?.version || roster?.version || '2.1.0').replace(/^v/, '')

  useEffect(() => {
    if (!open) return
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose()
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [open, onClose])

  if (!open) return null

  const compactCategoryBar = (
    <div
      role="tablist"
      aria-label={t('settings.categories')}
      className="flex shrink-0 items-center gap-1.5 overflow-x-auto border-b border-border/60 bg-muted/25 px-4 py-2 [scrollbar-width:none] md:hidden"
    >
      {TABS.map(({ id, labelKey, icon: Icon }) => {
        const active = tab === id
        return (
          <button
            key={id}
            type="button"
            role="tab"
            aria-selected={active}
            onClick={() => setTab(id)}
            className={cn(
              'inline-flex h-8 shrink-0 items-center gap-1.5 rounded-full px-3 text-xs font-medium whitespace-nowrap transition-colors cursor-pointer',
              active
                ? 'bg-primary text-primary-foreground'
                : 'text-muted-foreground hover:bg-accent hover:text-foreground',
            )}
          >
            <Icon className="size-3.5 shrink-0" />
            <span>{t(labelKey)}</span>
          </button>
        )
      })}
    </div>
  )

  if (mobile) {
    return (
      <div
        className="fixed inset-0 z-50 flex items-end bg-black/60 backdrop-blur-[2px]"
        onPointerDown={(e) => {
          if (e.target === e.currentTarget) onClose()
        }}
      >
        <div
          role="dialog"
          aria-modal="true"
          aria-label={t('settings.title')}
          className="sheet-slide-up safe-bottom flex max-h-[88dvh] w-full flex-col overflow-hidden rounded-t-[24px] border-t border-border/80 bg-popover text-popover-foreground shadow-2xl"
        >
          <div className="flex shrink-0 justify-center pt-2.5 pb-1">
            <span className="h-1 w-10 rounded-full bg-muted-foreground/30" aria-hidden />
          </div>
          <div className="flex shrink-0 items-center justify-between border-b border-border/50 px-5 py-2">
            <span className="text-[16px] font-semibold text-foreground">{t('settings.title')}</span>
            <button
              type="button"
              onClick={onClose}
              aria-label={t('settings.close')}
              className="flex size-9 items-center justify-center rounded-full text-muted-foreground transition-colors hover:bg-accent hover:text-foreground cursor-pointer"
            >
              <X className="size-4.5" />
            </button>
          </div>
          {compactCategoryBar}
          <div className="scrollbar-sleek flex min-h-0 flex-1 flex-col overflow-x-hidden overflow-y-auto px-5 py-4 pb-6">
            <SettingsTabContent
              tab={tab}
              installPrompt={installPrompt}
              onInstallPwa={onInstallPwa}
              onOpenPair={onOpenPair}
            />
          </div>
        </div>
      </div>
    )
  }

  const activeTabMeta = TABS.find((tb) => tb.id === tab)

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/60 p-2 backdrop-blur-[2px]"
      onMouseDown={(e) => {
        if (e.target === e.currentTarget) onClose()
      }}
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-label={t('settings.title')}
        className="flex h-[min(620px,90dvh)] w-[min(780px,calc(100vw-16px))] overflow-hidden rounded-[20px] border border-border bg-popover text-popover-foreground shadow-2xl"
      >
        <div className="hidden w-44 shrink-0 flex-col border-r border-border/60 bg-muted/35 p-3 md:flex">
          <div className="mb-2 px-2.5 pt-1 text-[13px] font-semibold text-foreground">{t('settings.title')}</div>
          <nav role="tablist" aria-label={t('settings.categories')} className="flex flex-col gap-0.5">
            {TABS.map(({ id, labelKey, icon: Icon }) => {
              const active = tab === id
              return (
                <button
                  key={id}
                  type="button"
                  role="tab"
                  aria-selected={active}
                  onClick={() => setTab(id)}
                  className={cn(
                    'flex h-8.5 items-center gap-2.5 rounded-[10px] px-2.5 text-[13px] transition-colors cursor-pointer',
                    active
                      ? 'bg-[var(--onyx-selected)] font-medium text-foreground'
                      : 'text-muted-foreground hover:bg-accent/60 hover:text-foreground',
                  )}
                >
                  <Icon className="size-4 shrink-0" />
                  <span>{t(labelKey)}</span>
                </button>
              )
            })}
          </nav>
          <div className="mt-auto px-2.5 pb-1 font-mono text-[11px] text-muted-foreground/70">
            kore v{ver}
          </div>
        </div>

        <div className="flex min-w-0 flex-1 flex-col">
          <div className="flex h-12 shrink-0 items-center justify-between border-b border-border/60 px-5">
            <span className="text-[14px] font-semibold text-foreground">
              {activeTabMeta ? t(activeTabMeta.labelKey) : ''}
            </span>
            <button
              type="button"
              onClick={onClose}
              aria-label={t('settings.close')}
              className="flex size-7 items-center justify-center rounded-full text-muted-foreground transition-colors hover:bg-accent hover:text-foreground cursor-pointer"
            >
              <X className="size-4" />
            </button>
          </div>
          {compactCategoryBar}
          <div className="scrollbar-sleek min-h-0 min-w-0 flex-1 overflow-x-hidden overflow-y-auto p-5 pb-6">
            <SettingsTabContent
              tab={tab}
              installPrompt={installPrompt}
              onInstallPwa={onInstallPwa}
              onOpenPair={onOpenPair}
            />
          </div>
        </div>
      </div>
    </div>
  )
}
