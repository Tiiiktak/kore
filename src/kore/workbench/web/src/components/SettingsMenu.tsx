import { useEffect, useState } from 'react'
import {
  Bell,
  Bot,
  Globe,
  Monitor,
  Moon,
  Palette,
  Server,
  Settings,
  Sun,
  Terminal,
  X,
} from 'lucide-react'
import { toast } from 'sonner'
import { AgentProfilesSettings } from '@/components/AgentProfilesSettings'
import { RemoteAccessSettings } from '@/components/RemoteAccessSettings'
import { ServerNotifySettings } from '@/components/ServerNotifySettings'
import { SystemUpgradeSection } from '@/components/SystemDialog'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogDescription, DialogTitle } from '@/components/ui/dialog'
import { Hint } from '@/components/Hint'
import { Segmented } from '@/components/Segmented'
import { useIsMobile } from '@/hooks/useIsMobile'
import { kConfigGet, kConfigSet } from '@/lib/api'
import {
  canNotify,
  requestNotifyPermission,
  setNotifySettings,
  useNotifySettings,
} from '@/lib/notify'
import { useRosterCtx } from '@/lib/roster-context'
import {
  fontGet,
  fontSet,
  mouseModeGet,
  mouseModeSet,
  rendererGet,
  type MouseMode,
  type Renderer,
} from '@/lib/term/settings'
import { broadcastTerminalSettings } from '@/lib/term/terminal'
import { getTheme, setTheme, subscribeTheme, type Theme } from '@/lib/theme'
import { openSettings, setUi, useUi, type SettingsTab } from '@/lib/ui'
import { cn } from '@/lib/utils'

const TABS: Array<{ id: SettingsTab; label: string; icon: typeof Palette }> = [
  { id: 'appearance', label: '外观', icon: Palette },
  { id: 'agents', label: 'Agent 配置', icon: Bot },
  { id: 'terminal', label: '终端', icon: Terminal },
  { id: 'notifications', label: '通知', icon: Bell },
  { id: 'remote', label: '远程访问', icon: Globe },
  { id: 'system', label: '系统', icon: Server },
]

const THEMES: Array<{ v: Theme; label: string; desc: string; icon: typeof Sun }> = [
  { v: 'light', label: '浅色', desc: '明亮通透', icon: Sun },
  { v: 'dark', label: '深色', desc: 'OLED 纯黑', icon: Moon },
  { v: 'auto', label: '跟随系统', desc: '自动切换', icon: Monitor },
]

const RENDERERS: Array<{ v: Renderer; label: string }> = [
  { v: 'auto', label: '自动' },
  { v: 'dom', label: 'DOM' },
  { v: 'webgl', label: 'WebGL' },
]

function SettingRow({
  label,
  desc,
  children,
}: {
  label: string
  desc?: string
  children: React.ReactNode
}) {
  return (
    <div className="flex items-start justify-between gap-4 py-3 first:pt-0 last:pb-0">
      <div className="min-w-0 flex-1">
        <div className="text-[13.5px] font-medium text-foreground">{label}</div>
        {desc && <p className="mt-0.5 text-xs leading-relaxed text-muted-foreground">{desc}</p>}
      </div>
      <div className="shrink-0 pt-0.5">{children}</div>
    </div>
  )
}

function Switch({
  checked,
  onChange,
  disabled,
}: {
  checked: boolean
  onChange: (v: boolean) => void
  disabled?: boolean
}) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      disabled={disabled}
      onClick={() => onChange(!checked)}
      className={cn(
        'relative h-5.5 w-10 shrink-0 rounded-full border transition-colors',
        disabled ? 'cursor-not-allowed opacity-40' : 'cursor-pointer',
        checked
          ? 'border-transparent bg-[var(--claude)]'
          : 'border-border bg-muted dark:bg-zinc-700/80',
      )}
    >
      <span
        className={cn(
          'absolute top-[2px] size-4 rounded-full shadow-xs transition-all',
          checked ? 'left-[20px] bg-white' : 'left-[2px] bg-white/90 dark:bg-zinc-300',
        )}
      />
    </button>
  )
}

function EventPill({
  on,
  onClick,
  children,
}: {
  on: boolean
  onClick: () => void
  children: React.ReactNode
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      aria-pressed={on}
      className={cn(
        'rounded-full px-2.5 py-1 text-xs font-medium transition-all',
        on
          ? 'bg-background text-foreground shadow-xs ring-1 ring-black/[0.06] dark:bg-white/[0.13] dark:text-foreground dark:ring-white/[0.1]'
          : 'text-muted-foreground hover:text-foreground',
      )}
    >
      {children}
    </button>
  )
}

function ThemeCards({ value, onChange }: { value: Theme; onChange: (v: Theme) => void }) {
  return (
    <div role="radiogroup" aria-label="外观主题" className="grid grid-cols-3 gap-2.5">
      {THEMES.map(({ v, label, desc, icon: Icon }) => {
        const active = value === v
        return (
          <button
            key={v}
            type="button"
            role="radio"
            aria-checked={active}
            onClick={() => onChange(v)}
            className={cn(
              'flex flex-col items-start gap-2 rounded-xl border p-3 text-left transition-all',
              active
                ? 'border-foreground/35 bg-foreground/[0.06] ring-1 ring-foreground/15'
                : 'border-border/70 bg-card/50 hover:border-foreground/20 hover:bg-accent/40',
            )}
          >
            {/* Mini schematic swatch */}
            <div
              className={cn(
                'flex h-10 w-full overflow-hidden rounded-lg border border-black/10 dark:border-white/10',
                v === 'light'
                  ? 'bg-[#ffffff]'
                  : v === 'dark'
                    ? 'bg-[#09090b]'
                    : 'bg-gradient-to-r from-[#ffffff] via-[#ffffff] to-[#09090b]',
              )}
            >
              <div
                className={cn(
                  'h-full w-1/3 border-r border-black/10 dark:border-white/10',
                  v === 'light'
                    ? 'bg-[#f4f4f5]'
                    : v === 'dark'
                      ? 'bg-[#000000]'
                      : 'bg-[#f4f4f5]',
                )}
              />
            </div>
            <div className="flex w-full items-center justify-between gap-1">
              <div>
                <div className="text-[13px] font-medium text-foreground">{label}</div>
                <div className="text-[11px] text-muted-foreground">{desc}</div>
              </div>
              <Icon
                className={cn(
                  'size-3.5 shrink-0',
                  active ? 'text-foreground' : 'text-muted-foreground/70',
                )}
              />
            </div>
          </button>
        )
      })}
    </div>
  )
}

function GpuMetricsSetting({ open }: { open: boolean }) {
  const [on, setOn] = useState<boolean | null>(null)
  useEffect(() => {
    if (!open) return
    kConfigGet()
      .then((r) => setOn(r.config?.sysinfo_gpu === '1'))
      .catch(() => {})
  }, [open])

  const flip = async (v: boolean) => {
    setOn(v)
    try {
      await kConfigSet({ sysinfo_gpu: v ? '1' : '' })
    } catch (e) {
      setOn(!v)
      toast.error('保存失败', { description: (e as Error).message })
    }
  }

  return (
    <SettingRow
      label="GPU 指标采集"
      desc="在各机器上轮询 nvidia-smi；驱动异常的机器可能卡顿。此设置对所有设备生效。"
    >
      <Switch checked={!!on} disabled={on === null} onChange={flip} />
    </SettingRow>
  )
}

function NotifySettingsSection() {
  const s = useNotifySettings()
  const supported = canNotify()

  const toggleBrowser = async (v: boolean) => {
    if (v && typeof Notification !== 'undefined' && Notification.permission !== 'granted') {
      const ok = await requestNotifyPermission()
      if (!ok) {
        setNotifySettings({ browser: false })
        return
      }
    }
    setNotifySettings({ browser: v })
  }

  return (
    <div className="divide-y divide-border/60">
      <SettingRow
        label="浏览器通知"
        desc={
          supported
            ? '当会话需要你回复或任务完成时弹出系统通知。'
            : '需安全上下文：从 127.0.0.1 / localhost 或 HTTPS 打开后可用。'
        }
      >
        <Switch checked={s.browser && supported} disabled={!supported} onChange={toggleBrowser} />
      </SettingRow>
      <SettingRow label="声音提示" desc="在收到关键状态变更时播放轻量提示音。">
        <Switch checked={s.sound} onChange={(v) => setNotifySettings({ sound: v })} />
      </SettingRow>
      <SettingRow label="通知事件" desc="选择哪些会话状态会触发提醒。">
        <div className="bg-foreground/[0.055] dark:bg-white/[0.055] ring-foreground/[0.06] dark:ring-white/[0.07] flex items-center gap-0.5 rounded-full p-[2px] ring-1">
          <EventPill
            on={s.events.waiting}
            onClick={() => setNotifySettings({ events: { waiting: !s.events.waiting } })}
          >
            需要你
          </EventPill>
          <EventPill
            on={s.events.done}
            onClick={() => setNotifySettings({ events: { done: !s.events.done } })}
          >
            刚完成
          </EventPill>
        </div>
      </SettingRow>
      <ServerNotifySettings />
    </div>
  )
}

export function SettingsMenu({ placement = 'footer' }: { placement?: 'footer' | 'topbar' }) {
  return placement === 'footer' ? (
    <button
      type="button"
      aria-label="设置"
      onClick={() => openSettings()}
      className="text-muted-foreground hover:bg-[var(--worktree-sidebar-accent)] hover:text-foreground inline-flex h-8 shrink-0 items-center gap-1.5 rounded-lg px-2 text-[13px] font-normal transition-colors"
    >
      <Settings className="size-4 shrink-0" />
      <span>设置</span>
    </button>
  ) : (
    <Hint label="设置" side="bottom">
      <button
        type="button"
        onClick={() => openSettings()}
        className="text-muted-foreground hover:bg-accent hover:text-foreground flex size-9 shrink-0 items-center justify-center rounded-xl transition-colors"
        aria-label="设置"
      >
        <Settings className="size-[18px]" strokeWidth={1.85} />
      </button>
    </Hint>
  )
}

export function SettingsDialog() {
  const { roster } = useRosterCtx()
  const mobile = useIsMobile()
  const { settingsOpen: open, settingsTab: tab } = useUi()
  const setOpen = (v: boolean) => setUi({ settingsOpen: v })
  const setTab = (next: SettingsTab) => setUi({ settingsTab: next })
  const [theme, setThemeState] = useState<Theme>(getTheme)
  const [renderer, setRendererState] = useState<Renderer>(rendererGet)
  const [mouseMode, setMouseModeState] = useState<MouseMode>(mouseModeGet)
  const [font, setFontState] = useState<number>(fontGet)

  useEffect(() => subscribeTheme(() => setThemeState(getTheme())), [])

  // Sync terminal/theme prefs whenever opened
  useEffect(() => {
    if (!open) return
    setThemeState(getTheme())
    setMouseModeState(mouseModeGet())
    setRendererState(rendererGet())
    setFontState(fontGet())
  }, [open])

  // Close mobile bottom sheet on Escape
  useEffect(() => {
    if (!open || !mobile) return
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') setUi({ settingsOpen: false })
    }
    document.addEventListener('keydown', onKey)
    return () => document.removeEventListener('keydown', onKey)
  }, [open, mobile])

  const pickTheme = (v: Theme) => {
    setTheme(v)
    setThemeState(v)
  }
  const pickRenderer = (v: Renderer) => {
    try {
      localStorage.setItem('kore.pane.renderer', v)
    } catch {
      /* ignore */
    }
    setRendererState(v)
    broadcastTerminalSettings()
  }
  const pickMouseMode = (v: MouseMode) => {
    const next = mouseModeSet(v)
    setMouseModeState(next)
    broadcastTerminalSettings()
  }
  const bumpFont = (d: number) => {
    const v = fontSet(font + d)
    setFontState(v)
    broadcastTerminalSettings()
  }

  const appearanceSection = (
    <div className="flex flex-col gap-3">
      <div>
        <div className="text-[13.5px] font-medium text-foreground">外观主题</div>
        <p className="mt-0.5 text-xs text-muted-foreground">
          深色模式采用高对比 OLED 纯黑界面，浅色模式保持清爽通透。
        </p>
      </div>
      <ThemeCards value={theme} onChange={pickTheme} />
    </div>
  )

  const terminalSection = (
    <div className="divide-y divide-border/60">
      <SettingRow
        label="终端渲染器"
        desc="「自动」在 Retina / HiDPI 屏优先 DOM 保持字迹锐利，1x 屏启用 WebGL。"
      >
        <Segmented
          ariaLabel="终端渲染器"
          value={renderer}
          onChange={pickRenderer}
          options={RENDERERS.map(({ v, label }) => ({ value: v, label }))}
        />
      </SettingRow>
      <SettingRow
        label="终端鼠标模式"
        desc="「文本选择」方便直接拖选复制；「原生透传」将点击和滚轮交给 tmux 应用。"
      >
        <Segmented
          ariaLabel="终端鼠标模式"
          value={mouseMode}
          onChange={pickMouseMode}
          options={[
            { value: 'select', label: '文本选择' },
            { value: 'native', label: '原生透传' },
          ]}
        />
      </SettingRow>
      <SettingRow label="终端字号" desc="调整 xterm 终端显示字号，立即同步所有打开的终端面板。">
        <div className="flex items-center gap-1.5">
          <Button
            variant="outline"
            size="icon"
            className="size-7.5 rounded-full"
            onClick={() => bumpFont(-1)}
            aria-label="字号减小"
          >
            −
          </Button>
          <span className="w-11 text-center font-mono text-xs tabular-nums">{font}px</span>
          <Button
            variant="outline"
            size="icon"
            className="size-7.5 rounded-full"
            onClick={() => bumpFont(1)}
            aria-label="字号增大"
          >
            +
          </Button>
        </div>
      </SettingRow>
    </div>
  )

  const systemSection = (
    <div className="flex flex-col gap-4">
      <SystemUpgradeSection />
      <div className="border-t border-border/60 pt-3">
        <GpuMetricsSetting open={open} />
      </div>
      {!mobile && (
        <div className="border-t border-border/60 pt-3 text-xs text-muted-foreground">
          快捷提示：按 <kbd className="rounded-md border border-border/70 bg-foreground/[0.05] px-1.5 py-0.5 font-mono text-[10.5px]">⌘K</kbd> 打开命令面板，按{' '}
          <kbd className="rounded-md border border-border/70 bg-foreground/[0.05] px-1.5 py-0.5 font-mono text-[10.5px]">⌘/</kbd> 查看全部快捷键。
        </div>
      )}
    </div>
  )

  return (
    <>
      {/* Desktop: Centered spacious two-column Settings Dialog */}
      {!mobile && (
        <Dialog open={open} onOpenChange={setOpen}>
          <DialogContent
            showCloseButton={false}
            className="gap-0 overflow-hidden rounded-[20px] p-0 sm:max-w-[740px]"
          >
            <DialogTitle className="sr-only">设置</DialogTitle>
            <DialogDescription className="sr-only">
              配置 Kore 外观主题、多 Agent 实例、终端显示、通知提醒与集群系统选项
            </DialogDescription>
            <div className="flex h-[520px] min-h-0">
              {/* Left settings navigation rail */}
              <div className="bg-muted/35 border-border/60 flex w-44 shrink-0 flex-col border-r p-3">
                <div className="mb-2 px-2.5 pt-1 text-[13px] font-semibold text-foreground">设置</div>
                <nav className="flex flex-col gap-0.5" aria-label="设置分类">
                  {TABS.map(({ id, label, icon: Icon }) => {
                    const active = tab === id
                    return (
                      <button
                        key={id}
                        type="button"
                        onClick={() => setTab(id)}
                        className={cn(
                          'flex h-8.5 items-center gap-2.5 rounded-[10px] px-2.5 text-[13px] transition-colors',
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

              {/* Right active panel */}
              <div className="flex min-w-0 flex-1 flex-col">
                <div className="border-border/50 flex h-12 shrink-0 items-center justify-between border-b px-5">
                  <span className="text-[14px] font-semibold text-foreground">
                    {TABS.find((t) => t.id === tab)?.label}
                  </span>
                  <button
                    type="button"
                    onClick={() => setOpen(false)}
                    aria-label="关闭设置"
                    className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground flex size-7 items-center justify-center rounded-full transition-colors"
                  >
                    <X className="size-4" />
                  </button>
                </div>
                <div className="scrollbar-sleek min-h-0 min-w-0 flex-1 overflow-x-hidden overflow-y-auto p-5">
                  {tab === 'appearance' && appearanceSection}
                  {tab === 'agents' && <AgentProfilesSettings />}
                  {tab === 'terminal' && terminalSection}
                  {tab === 'notifications' && <NotifySettingsSection />}
                  {tab === 'remote' && <RemoteAccessSettings />}
                  {tab === 'system' && systemSection}
                </div>
              </div>
            </div>
          </DialogContent>
        </Dialog>
      )}

      {/* Mobile: Native-feeling Antigravity Bottom Sheet Drawer */}
      {mobile && open && (
        <div
          className="fixed inset-0 z-50 flex items-end bg-black/60 backdrop-blur-[2px]"
          onClick={() => setOpen(false)}
        >
          <div
            role="dialog"
            aria-modal="true"
            aria-label="设置"
            onClick={(e) => e.stopPropagation()}
            className="sheet-slide-up safe-bottom border-border/80 bg-popover flex max-h-[86dvh] w-full flex-col overflow-hidden rounded-t-[24px] border-t shadow-2xl"
          >
            {/* Grab handle */}
            <div className="flex justify-center pt-2.5 pb-1">
              <span className="bg-muted-foreground/30 h-1 w-10 rounded-full" aria-hidden />
            </div>

            <div className="border-border/50 flex items-center justify-between border-b px-5 py-2.5">
              <span className="text-[16px] font-semibold text-foreground">设置</span>
              <button
                type="button"
                onClick={() => setOpen(false)}
                aria-label="关闭设置"
                className="text-muted-foreground hover:bg-accent hover:text-foreground flex size-8 items-center justify-center rounded-full transition-colors"
              >
                <X className="size-4.5" />
              </button>
            </div>

            <div className="scrollbar-sleek flex min-h-0 flex-1 flex-col gap-6 overflow-y-auto px-5 py-4">
              <section>
                <div className="mb-2.5 text-xs font-medium tracking-wide text-muted-foreground">
                  外观
                </div>
                {appearanceSection}
              </section>
              <section>
                <div className="mb-2.5 text-xs font-medium tracking-wide text-muted-foreground">
                  Agent 配置
                </div>
                <AgentProfilesSettings />
              </section>
              <section>
                <div className="mb-2 text-xs font-medium tracking-wide text-muted-foreground">
                  终端
                </div>
                {terminalSection}
              </section>
              <section>
                <div className="mb-2 text-xs font-medium tracking-wide text-muted-foreground">
                  通知与离线推送
                </div>
                <NotifySettingsSection />
              </section>
              <section>
                <div className="mb-2 text-xs font-medium tracking-wide text-muted-foreground">
                  远程访问与手机配对
                </div>
                <RemoteAccessSettings />
              </section>
              <section>
                <div className="mb-2 text-xs font-medium tracking-wide text-muted-foreground">
                  系统与版本
                </div>
                {systemSection}
              </section>
            </div>
          </div>
        </div>
      )}
    </>
  )
}
