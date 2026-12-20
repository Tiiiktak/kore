import { useState, type ReactNode } from 'react'
import { Database, Download, Languages, Loader2, Moon, RefreshCw, Sun, Trash2, Volume2 } from 'lucide-react'
import { toast } from 'sonner'
import type { AppLanguage, I18nKey } from '@/core/i18n'
import { getActiveSessionView } from '@/core/objectModel'
import { appStore, useAppStore } from '@/core/store'
import { useI18n } from '@/core/useI18n'
import type { CursorStyle, DensityMode } from '@/core/types'
import { cn } from '@/core/utils'
import { koreWs } from '@/core/ws'
import { SettingsHostsTab } from '@/views/SettingsHostsTab'
import type { BeforeInstallPromptEvent } from '@/views/viewUtils'

export type SettingsTabId = 'appearance' | 'terminal' | 'hosts' | 'sync' | 'shortcuts'

const FONT_FAMILIES = [
  { label: 'Geist Mono / System', value: '"Geist Mono", ui-monospace, SFMono-Regular, Menlo, monospace' },
  {
    label: 'JetBrains Mono',
    value: '"JetBrains Mono", "SF Mono", "Fira Code", ui-monospace, SFMono-Regular, Menlo, monospace',
  },
  { label: 'SF Mono / Menlo', value: '"SF Mono", Menlo, Monaco, Consolas, monospace' },
  { label: 'Fira Code', value: '"Fira Code", ui-monospace, monospace' },
]

const SCROLLBACK_PRESETS = [2000, 10000, 25000, 50000] as const

const SHORTCUTS: Array<{ keys: string[]; alt?: string; descKey: I18nKey }> = [
  { keys: ['⌘', 'K'], alt: '⇧⌘P', descKey: 'settings.scPalette' },
  { keys: ['⌘', 'D'], alt: '⌘\\', descKey: 'settings.scSplitRight' },
  { keys: ['⇧', '⌘', 'D'], alt: '⇧⌘\\', descKey: 'settings.scSplitDown' },
  { keys: ['⌘', 'T'], descKey: 'settings.scNewTab' },
  { keys: ['⌘', 'W'], descKey: 'settings.scClosePane' },
  { keys: ['⇧', '⌘', 'Z'], descKey: 'settings.scUndoClose' },
  { keys: ['⇧', '⌘', '↩'], descKey: 'settings.scZoom' },
  { keys: ['⌘', 'F'], descKey: 'settings.scSearch' },
  { keys: ['⌘', 'B'], descKey: 'settings.scSidebar' },
  { keys: ['Alt', '← / →'], descKey: 'settings.scHistory' },
  { keys: ['⌘', '⌥', '←↑↓→'], descKey: 'settings.scFocusDir' },
  { keys: ['⌘', '[ / ]'], descKey: 'settings.scCyclePane' },
  { keys: ['⇧', '⌘', '[ / ]'], descKey: 'settings.scCycleTab' },
]

function SegmentedControl<T extends string>({
  value,
  onChange,
  options,
  ariaLabel,
}: {
  value: T
  onChange: (v: T) => void
  options: Array<{ value: T; label: string }>
  ariaLabel: string
}) {
  return (
    <div role="radiogroup" aria-label={ariaLabel} className="agy-onyx-well inline-flex items-center gap-0.5 rounded-full p-[2px]">
      {options.map((opt) => {
        const active = value === opt.value
        return (
          <button
            key={opt.value}
            type="button"
            role="radio"
            aria-checked={active}
            onClick={() => onChange(opt.value)}
            className={cn(
              'h-7 rounded-full px-2.5 text-xs font-medium transition-all cursor-pointer',
              active ? 'agy-onyx-key text-foreground' : 'text-muted-foreground hover:text-foreground',
            )}
          >
            {opt.label}
          </button>
        )
      })}
    </div>
  )
}

function ToggleSwitch({
  checked,
  onChange,
  ariaLabel,
}: {
  checked: boolean
  onChange: (n: boolean) => void
  ariaLabel: string
}) {
  return (
    <button
      type="button"
      role="switch"
      aria-label={ariaLabel}
      aria-checked={checked}
      onClick={() => onChange(!checked)}
      className={cn(
        'relative inline-flex h-5 w-9 shrink-0 items-center rounded-full border border-transparent transition-colors cursor-pointer',
        checked ? 'bg-primary' : 'bg-muted-foreground/30',
      )}
    >
      <span
        className={cn(
          'pointer-events-none block size-4 rounded-full shadow-xs transition-transform',
          checked ? 'translate-x-4 bg-primary-foreground' : 'translate-x-0.5 bg-background',
        )}
      />
    </button>
  )
}

function SettingSection({ title, desc, children }: { title: string; desc?: string; children: ReactNode }) {
  return (
    <section className="flex flex-col gap-2">
      <div>
        <h3 className="text-[11.5px] font-semibold tracking-wide text-muted-foreground">{title}</h3>
        {desc && <p className="mt-0.5 text-xs text-muted-foreground/85">{desc}</p>}
      </div>
      <div className="divide-y divide-border/60 rounded-2xl border border-border/65 bg-muted/30 px-3.5 py-3">
        {children}
      </div>
    </section>
  )
}

function SettingRow({ label, desc, children }: { label: ReactNode; desc?: ReactNode; children: ReactNode }) {
  return (
    <div className="flex flex-col items-start gap-2 py-3 first:pt-0 last:pb-0 sm:flex-row sm:items-center sm:justify-between sm:gap-4">
      <div className="min-w-0 flex-1">
        <div className="text-[13px] font-medium text-foreground">{label}</div>
        {desc && <p className="mt-0.5 text-xs leading-relaxed text-muted-foreground">{desc}</p>}
      </div>
      <div className="shrink-0">{children}</div>
    </div>
  )
}

export function SettingsTabContent({
  tab,
  installPrompt,
  onInstallPwa,
  onOpenPair,
}: {
  tab: SettingsTabId
  installPrompt: BeforeInstallPromptEvent | null
  onInstallPwa: () => void
  onOpenPair?: () => void
}) {
  const { prefs, roster, model, wsState, rttMs, profiles, activeProfileId, workspaces } = useAppStore()
  const { t, prefLang, setLanguage } = useI18n()
  const [syncing, setSyncing] = useState(false)
  const [confirmClear, setConfirmClear] = useState(false)
  const [clearing, setClearing] = useState(false)

  const nodes = roster?.nodes ?? []
  const activeProfile = profiles.find((p) => p.id === activeProfileId)
  const activeSessionView = getActiveSessionView(model)
  const liveRevision =
    activeSessionView?.revision ??
    Object.values(model.views).reduce((max, v) => Math.max(max, v.revision || 0), 0)
  const wsLastSeq = koreWs.lastSeq()
  const serverVersion = model.serverStatus?.version || roster?.version || '2.1.0'
  const selfNodeIp = nodes.find((n) => n.self)?.node_ip || ''
  const friendlySelfHost = appStore.nodeLabel(selfNodeIp)

  async function handleManualSync() {
    setSyncing(true)
    try {
      await appStore.syncNow()
      toast.success(t('settings.syncSuccess'))
    } catch {
      toast.error(t('settings.syncFailed'))
    } finally {
      setSyncing(false)
    }
  }

  async function handleClearCache() {
    setClearing(true)
    try {
      await appStore.resetLocalCache()
      setConfirmClear(false)
      toast.success(t('settings.cacheCleared'))
    } finally {
      setClearing(false)
    }
  }

  return (
    <div className="flex flex-col gap-5 text-xs">
      {tab === 'appearance' && (
        <>
          <div className="flex flex-col gap-2.5">
            <div>
              <div className="text-[13.5px] font-medium text-foreground">{t('settings.themeTitle')}</div>
              <p className="mt-0.5 text-xs text-muted-foreground">
                {t('settings.themeDesc')}
              </p>
            </div>
            <div className="grid grid-cols-2 gap-2.5">
              {(
                [
                  { id: 'dark', title: t('settings.themeDark'), desc: t('settings.themeDarkDesc'), Icon: Moon },
                  { id: 'light', title: t('settings.themeLight'), desc: t('settings.themeLightDesc'), Icon: Sun },
                ] as const
              ).map(({ id, title, desc, Icon }) => {
                const active = prefs.theme === id
                return (
                  <button
                    key={id}
                    type="button"
                    onClick={() => appStore.setPrefs({ theme: id })}
                    className={cn(
                      'flex flex-col items-start gap-2 rounded-xl border p-3 text-left transition-all cursor-pointer',
                      active
                        ? 'border-foreground/35 bg-[var(--onyx-selected)] ring-1 ring-foreground/15'
                        : 'border-border/70 bg-card/60 hover:border-foreground/20 hover:bg-accent/40',
                    )}
                  >
                    <div
                      className={cn(
                        'flex h-10 w-full overflow-hidden rounded-lg border border-border/80',
                        id === 'light' ? 'bg-[#ffffff]' : 'bg-[#09090b]',
                      )}
                    >
                      <div
                        className={cn(
                          'h-full w-1/3 border-r border-border/70',
                          id === 'light' ? 'bg-[#f4f4f5]' : 'bg-[#111114]',
                        )}
                      />
                    </div>
                    <div className="flex w-full items-center justify-between gap-1">
                      <div className="min-w-0">
                        <div className="truncate text-[13px] font-medium text-foreground">{title}</div>
                        <div className="truncate text-[11px] text-muted-foreground">{desc}</div>
                      </div>
                      <Icon className={cn('size-3.5 shrink-0', active ? 'text-foreground' : 'text-muted-foreground/70')} />
                    </div>
                  </button>
                )
              })}
            </div>
          </div>

          <SettingSection title={t('settings.languageSection')}>
            <SettingRow
              label={
                <span className="inline-flex items-center gap-1.5">
                  <Languages className="size-3.5 text-muted-foreground" />
                  <span>{t('settings.languageLabel')}</span>
                </span>
              }
              desc={t('settings.languageDesc')}
            >
              <SegmentedControl<AppLanguage>
                ariaLabel={t('settings.languageLabel')}
                value={prefLang}
                onChange={setLanguage}
                options={[
                  { value: 'system', label: t('settings.langSystem') },
                  { value: 'zh-Hans', label: t('settings.langZh') },
                  { value: 'en', label: t('settings.langEn') },
                ]}
              />
            </SettingRow>
          </SettingSection>

          <SettingSection title={t('settings.layoutSection')}>
            <SettingRow label={t('settings.densityLabel')} desc={t('settings.densityDesc')}>
              <SegmentedControl<DensityMode>
                ariaLabel={t('settings.densityLabel')}
                value={prefs.density}
                onChange={(next) => appStore.setPrefs({ density: next })}
                options={[
                  { value: 'comfortable', label: t('settings.densityComfortable') },
                  { value: 'compact', label: t('settings.densityCompact') },
                ]}
              />
            </SettingRow>
            <SettingRow label={t('settings.sidebarDefaultLabel')} desc={t('settings.sidebarDefaultDesc')}>
              <SegmentedControl<'workspace' | 'activity' | 'project'>
                ariaLabel={t('sidebar.groupByAria')}
                value={prefs.sidebarGroupBy === 'node' ? 'project' : prefs.sidebarGroupBy}
                onChange={(v) => appStore.setPrefs({ sidebarGroupBy: v })}
                options={[
                  { value: 'workspace', label: t('sidebar.modeWorkspace') },
                  { value: 'activity', label: t('sidebar.modeActivity') },
                  { value: 'project', label: t('sidebar.modeProject') },
                ]}
              />
            </SettingRow>
          </SettingSection>
        </>
      )}

      {tab === 'terminal' && (
        <>
          <SettingSection title={t('settings.fontSection')}>
            <SettingRow label={t('settings.fontSizeLabel')} desc={t('settings.fontSizeDesc')}>
              <div className="flex items-center gap-2.5">
                <input
                  type="range"
                  min={11}
                  max={20}
                  step={1}
                  value={prefs.fontSize}
                  onChange={(e) => appStore.setPrefs({ fontSize: Number(e.target.value) })}
                  className="w-28 accent-primary cursor-pointer"
                />
                <span className="w-10 rounded-md border border-border bg-card px-1.5 py-0.5 text-center font-mono text-[11px] text-foreground">
                  {prefs.fontSize}px
                </span>
              </div>
            </SettingRow>
            <SettingRow label={t('settings.fontFamilyLabel')}>
              <select
                value={FONT_FAMILIES.some((f) => f.value === prefs.fontFamily) ? prefs.fontFamily : FONT_FAMILIES[0].value}
                onChange={(e) => appStore.setPrefs({ fontFamily: e.target.value })}
                className="h-8 rounded-lg border border-border bg-background px-2.5 text-xs text-foreground outline-none focus:border-foreground/30"
              >
                {FONT_FAMILIES.map((f) => (
                  <option key={f.label} value={f.value}>
                    {f.label}
                  </option>
                ))}
              </select>
            </SettingRow>
            <SettingRow label={t('settings.scrollbackLabel')} desc={t('settings.scrollbackDesc')}>
              <SegmentedControl<string>
                ariaLabel={t('settings.scrollbackLabel')}
                value={String(prefs.scrollback)}
                onChange={(v) => appStore.setPrefs({ scrollback: Number(v) })}
                options={SCROLLBACK_PRESETS.map((n) => ({
                  value: String(n),
                  label: n >= 1000 ? `${n / 1000}k` : String(n),
                }))}
              />
            </SettingRow>
            <SettingRow label={t('settings.cursorStyleLabel')} desc={t('settings.cursorStyleDesc')}>
              <SegmentedControl<CursorStyle>
                ariaLabel={t('settings.cursorStyleLabel')}
                value={prefs.cursorStyle}
                onChange={(v) => appStore.setPrefs({ cursorStyle: v })}
                options={[
                  { value: 'block', label: t('settings.cursorBlock') },
                  { value: 'bar', label: t('settings.cursorBar') },
                  { value: 'underline', label: t('settings.cursorUnderline') },
                ]}
              />
            </SettingRow>
          </SettingSection>

          <SettingSection title={t('settings.interactionSection')}>
            <SettingRow
              label={
                <span className="inline-flex items-center gap-1.5">
                  <Volume2 className="size-3.5 text-muted-foreground" />
                  <span>{t('settings.soundLabel')}</span>
                </span>
              }
              desc={t('settings.soundDesc')}
            >
              <ToggleSwitch
                ariaLabel={t('settings.soundLabel')}
                checked={prefs.soundEnabled}
                onChange={(v) => appStore.setPrefs({ soundEnabled: v })}
              />
            </SettingRow>
            <SettingRow label={t('settings.mobileReflowLabel')} desc={t('settings.mobileReflowDesc')}>
              <ToggleSwitch
                ariaLabel={t('settings.mobileReflowLabel')}
                checked={prefs.mobileReflow}
                onChange={(v) => appStore.setPrefs({ mobileReflow: v })}
              />
            </SettingRow>
            <SettingRow label={t('settings.defaultNodeLabel')}>
              <select
                value={prefs.defaultNodeIp}
                onChange={(e) => appStore.setPrefs({ defaultNodeIp: e.target.value })}
                className="h-8 max-w-[200px] rounded-lg border border-border bg-background px-2 text-xs text-foreground outline-none"
              >
                <option value="">{t('settings.defaultNodeAuto')}</option>
                {nodes.map((n) => (
                  <option key={n.node_ip} value={n.node_ip}>
                    {appStore.nodeLabel(n.node_ip)} ({n.node_ip})
                  </option>
                ))}
              </select>
            </SettingRow>
            <SettingRow label={t('settings.defaultCwdLabel')}>
              <input
                type="text"
                value={prefs.defaultCwd}
                onChange={(e) => appStore.setPrefs({ defaultCwd: e.target.value })}
                placeholder="~"
                className="h-8 w-44 rounded-lg border border-border bg-background px-2.5 font-mono text-xs text-foreground outline-none focus:border-foreground/30"
              />
            </SettingRow>
          </SettingSection>
        </>
      )}

      {tab === 'hosts' && <SettingsHostsTab onOpenPair={onOpenPair} />}

      {tab === 'sync' && (
        <>
          <SettingSection title={t('settings.syncSection')}>
            <SettingRow
              label={t('settings.syncStatusLabel')}
              desc={
                activeProfile
                  ? t('settings.syncStatusNode', {
                      host: friendlySelfHost || activeProfile.name || activeProfile.baseUrl,
                      version: serverVersion.replace(/^v/, ''),
                    })
                  : t('settings.syncStatusDesc')
              }
            >
              <button
                type="button"
                disabled={syncing}
                onClick={() => void handleManualSync()}
                className="inline-flex h-8 items-center gap-1.5 rounded-lg border border-border bg-card px-2.5 text-xs font-medium text-foreground transition-colors hover:bg-accent disabled:opacity-50 cursor-pointer"
              >
                {syncing ? <Loader2 className="size-3.5 animate-spin" /> : <RefreshCw className="size-3.5" />}
                <span>{t('settings.syncNow')}</span>
              </button>
            </SettingRow>

            <div className="grid grid-cols-3 gap-2 pt-3">
              <div className="rounded-xl border border-border/65 bg-card/80 px-3 py-2">
                <div className="text-[10.5px] text-muted-foreground">{t('settings.sessionRevision')}</div>
                <div className="mt-0.5 font-mono text-[13px] font-semibold text-foreground tabular-nums">
                  #{liveRevision}
                </div>
              </div>
              <div className="rounded-xl border border-border/65 bg-card/80 px-3 py-2">
                <div className="text-[10.5px] text-muted-foreground">{t('settings.wsEventSeq')}</div>
                <div className="mt-0.5 font-mono text-[13px] font-semibold text-foreground tabular-nums">
                  #{wsLastSeq}
                </div>
              </div>
              <div className="rounded-xl border border-border/65 bg-card/80 px-3 py-2">
                <div className="text-[10.5px] text-muted-foreground">{t('settings.rttLabel')}</div>
                <div className="mt-0.5 flex items-center gap-1.5 font-mono text-[13px] font-semibold text-foreground tabular-nums">
                  <span
                    className={cn(
                      'size-1.5 rounded-full',
                      wsState === 'open'
                        ? 'bg-[var(--ok)]'
                        : wsState === 'reconnecting' || wsState === 'connecting'
                          ? 'bg-[var(--warn)]'
                          : 'bg-[var(--bad)]',
                    )}
                  />
                  <span>{rttMs !== null ? `${rttMs} ms` : wsState}</span>
                </div>
              </div>
            </div>
          </SettingSection>

          <SettingSection title={t('settings.cacheSection')}>
            <SettingRow
              label={
                <span className="inline-flex items-center gap-1.5">
                  <Database className="size-3.5 text-muted-foreground" />
                  <span>{t('settings.cacheLabel')}</span>
                </span>
              }
              desc={t('settings.cacheDesc', {
                sessions: model.sessions.length || workspaces.length,
                profiles: profiles.length,
              })}
            >
              {confirmClear ? (
                <div className="flex items-center gap-1.5">
                  <button
                    type="button"
                    disabled={clearing}
                    onClick={() => void handleClearCache()}
                    className="h-8 rounded-lg bg-[var(--bad)] px-2.5 text-xs font-medium text-white cursor-pointer"
                  >
                    {t('settings.confirmClearCache')}
                  </button>
                  <button
                    type="button"
                    onClick={() => setConfirmClear(false)}
                    className="h-8 rounded-lg border border-border bg-card px-2.5 text-xs text-foreground hover:bg-accent cursor-pointer"
                  >
                    {t('app.cancel')}
                  </button>
                </div>
              ) : (
                <button
                  type="button"
                  onClick={() => setConfirmClear(true)}
                  className="inline-flex h-8 items-center gap-1.5 rounded-lg border border-border bg-card px-3 text-xs text-muted-foreground transition-colors hover:border-[var(--bad)]/50 hover:bg-[var(--bad-bg)] hover:text-[var(--bad)] cursor-pointer"
                >
                  <Trash2 className="size-3.5" />
                  <span>{t('settings.clearCache')}</span>
                </button>
              )}
            </SettingRow>
          </SettingSection>

          <SettingSection title={t('settings.pwaSection')}>
            <SettingRow
              label={t('settings.pwaLabel')}
              desc={installPrompt ? t('settings.pwaDescReady') : t('settings.pwaDescInstalled')}
            >
              <button
                type="button"
                disabled={!installPrompt}
                onClick={onInstallPwa}
                className="inline-flex h-8 items-center gap-1.5 rounded-lg bg-primary px-3 text-xs font-medium text-primary-foreground transition-opacity hover:opacity-90 disabled:opacity-40 cursor-pointer"
              >
                <Download className="size-3.5" />
                <span>{t('settings.pwaInstall')}</span>
              </button>
            </SettingRow>
          </SettingSection>
        </>
      )}

      {tab === 'shortcuts' && (
        <SettingSection title={t('settings.shortcutsSection')} desc={t('settings.shortcutsDesc')}>
          {SHORTCUTS.map((s) => (
            <div key={s.descKey} className="flex items-center justify-between gap-3 py-2.5 first:pt-0 last:pb-0">
              <span className="text-[13px] text-foreground">{t(s.descKey)}</span>
              <div className="flex shrink-0 items-center gap-1">
                {s.keys.map((k) => (
                  <kbd
                    key={k}
                    className="inline-flex h-5.5 min-w-5.5 items-center justify-center rounded-md border border-border bg-card px-1.5 font-mono text-[10.5px] font-medium text-foreground"
                  >
                    {k}
                  </kbd>
                ))}
                {s.alt && <span className="ml-1 font-mono text-[10.5px] text-muted-foreground">/ {s.alt}</span>}
              </div>
            </div>
          ))}
        </SettingSection>
      )}
    </div>
  )
}
