import { useEffect, useState } from 'react'
import { ChevronRight, Monitor, Moon, Settings, Sun } from 'lucide-react'
import { Button } from '@/components/ui/button'
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover'
import { getTheme, setTheme, subscribeTheme, type Theme } from '@/lib/theme'
import { fontGet, fontSet, mouseModeGet, mouseModeSet, rendererGet, type MouseMode, type Renderer } from '@/lib/term/settings'
import { Segmented } from '@/components/Segmented'
import { canNotify, requestNotifyPermission, setNotifySettings, useNotifySettings } from '@/lib/notify'
import { broadcastTerminalSettings } from '@/lib/term/terminal'
import { Hint } from '@/components/Hint'
import { setUi } from '@/lib/ui'
import { kConfigGet, kConfigSet } from '@/lib/api'
import { toast } from 'sonner'
import { useRosterCtx } from '@/lib/roster-context'
import { cn } from '@/lib/utils'

const THEMES: { v: Theme; label: string; icon: typeof Sun }[] = [
  { v: 'light', label: '浅色', icon: Sun },
  { v: 'dark', label: '深色', icon: Moon },
  { v: 'auto', label: '跟随系统', icon: Monitor },
]
const RENDERERS: { v: Renderer; label: string }[] = [
  { v: 'auto', label: '自动' },
  { v: 'dom', label: 'DOM' },
  { v: 'webgl', label: 'WebGL' },
]

function Row({ label, children }: { label: string; children: React.ReactNode }) {
  return (
    <div className="flex items-center justify-between gap-4">
      <span className="text-sm font-medium">{label}</span>
      {children}
    </div>
  )
}

// iOS-style switch with high-contrast track & knob in both Light and Dark themes.
function Switch({ checked, onChange, disabled }: { checked: boolean; onChange: (v: boolean) => void; disabled?: boolean }) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      disabled={disabled}
      onClick={() => onChange(!checked)}
      className={cn(
        'relative h-5 w-9 shrink-0 rounded-full border transition-colors',
        disabled ? 'cursor-not-allowed opacity-40' : '',
        checked ? 'border-transparent bg-[var(--claude)]' : 'border-border bg-muted dark:bg-zinc-700/80',
      )}
    >
      <span
        className={cn(
          'absolute top-px size-4 rounded-full shadow-xs transition-all',
          checked ? 'left-[17px] bg-white' : 'left-px bg-white/85 dark:bg-zinc-300',
        )}
      />
    </button>
  )
}

function EventPill({ on, onClick, children }: { on: boolean; onClick: () => void; children: React.ReactNode }) {
  return (
    <button
      type="button"
      onClick={onClick}
      aria-pressed={on}
      className={cn(
        'rounded-sm border px-2 py-1 text-xs font-medium transition-colors',
        on
          ? 'bg-[var(--segment-active)] border-[var(--segment-active-border)] text-foreground shadow-2xs'
          : 'border-transparent text-muted-foreground hover:text-foreground',
      )}
    >
      {children}
    </button>
  )
}

// GPU metrics in the overview's machine strip. A BOARD setting (server config, shared by every
// device), off by default: it runs nvidia-smi on every node each poll, which hangs on a host
// with a broken NVIDIA driver.
function GpuMetricsRow({ open }: { open: boolean }) {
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
    <div className="flex flex-col gap-1">
      <Row label="GPU 指标">
        <Switch checked={!!on} disabled={on === null} onChange={flip} />
      </Row>
      <p className="text-muted-foreground text-xs leading-relaxed">在各机器上运行 nvidia-smi；驱动异常的机器上它会卡住。对所有设备生效。</p>
    </div>
  )
}

// Notification prefs — browser (Notification API) + sound (WebAudio beep) + which events fire.
// All alerts route through lib/notify; this is just its control surface.
function NotifySection() {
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
    <div className="flex flex-col gap-2.5 border-t pt-2.5">
      <Row label="浏览器通知">
        <Switch checked={s.browser && supported} disabled={!supported} onChange={toggleBrowser} />
      </Row>
      {!supported && (
        <p className="text-muted-foreground text-xs leading-relaxed">
          浏览器通知需安全上下文：从 <kbd className="bg-muted rounded px-1">127.0.0.1</kbd>/localhost 或 HTTPS 打开才可用。
        </p>
      )}
      <Row label="声音提示">
        <Switch checked={s.sound} onChange={(v) => setNotifySettings({ sound: v })} />
      </Row>
      <Row label="通知事件">
        <div className="bg-muted flex items-center gap-0.5 rounded-md p-0.5">
          <EventPill on={s.events.waiting} onClick={() => setNotifySettings({ events: { waiting: !s.events.waiting } })}>
            需要你
          </EventPill>
          <EventPill on={s.events.done} onClick={() => setNotifySettings({ events: { done: !s.events.done } })}>
            刚完成
          </EventPill>
        </div>
      </Row>
    </div>
  )
}

// Everyday display + notification prefs only. Version / upgrade / rollback / proxy are ops,
// not preferences — they live in the 版本与升级 dialog (SystemDialog) behind the last row.
export function SettingsMenu({ placement = 'footer' }: { placement?: 'footer' | 'topbar' }) {
  const { roster } = useRosterCtx()
  const [open, setOpen] = useState(false)
  const [theme, setThemeState] = useState<Theme>(getTheme)
  const [renderer, setRendererState] = useState<Renderer>(rendererGet)
  const [mouseMode, setMouseModeState] = useState<MouseMode>(mouseModeGet)
  const [font, setFontState] = useState<number>(fontGet)

  useEffect(() => subscribeTheme(() => setThemeState(getTheme())), [])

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

  return (
    <Popover
      open={open}
      onOpenChange={(v) => {
        setOpen(v)
        if (v) {
          setThemeState(getTheme()) // the ⌘K palette can change it too
          setMouseModeState(mouseModeGet())
        }
      }}
    >
      {placement === 'footer' ? (
        <PopoverTrigger asChild>
          <button
            type="button"
            aria-label="设置"
            className="text-muted-foreground hover:bg-[var(--worktree-sidebar-accent)] hover:text-foreground inline-flex h-9 min-w-0 flex-1 items-center gap-2 rounded-lg px-2.5 text-sm font-normal transition-colors"
          >
            <Settings className="size-4 shrink-0" />
            <span className="truncate">设置</span>
          </button>
        </PopoverTrigger>
      ) : (
        <Hint label="设置" side="bottom">
          <PopoverTrigger asChild>
            <Button
              variant="ghost"
              size="icon"
              className="text-muted-foreground hover:bg-[var(--worktree-sidebar-accent)] hover:text-foreground size-8 rounded-lg"
              aria-label="设置"
            >
              <Settings className="size-4" />
            </Button>
          </PopoverTrigger>
        </Hint>
      )}
      <PopoverContent
        side={placement === 'footer' ? 'top' : 'bottom'}
        align={placement === 'footer' ? 'start' : 'end'}
        sideOffset={8}
        collisionPadding={12}
        onOpenAutoFocus={(e) => e.preventDefault()}
        className="w-72"
      >
        <div className="flex flex-col gap-3.5">
          <Row label="外观">
            <Segmented
              ariaLabel="外观主题"
              value={theme}
              onChange={pickTheme}
              options={THEMES.map(({ v, label, icon: Icon }) => ({
                value: v,
                label: <Icon className="size-3.5" />,
                title: label,
              }))}
            />
          </Row>
          <div className="flex flex-col gap-1">
            <Row label="终端渲染器">
              <Segmented
                ariaLabel="终端渲染器"
                value={renderer}
                onChange={pickRenderer}
                options={RENDERERS.map(({ v, label }) => ({ value: v, label }))}
              />
            </Row>
            <p className="text-muted-foreground text-xs leading-relaxed">
              「自动」在 HiDPI / Retina（DPR ≠ 1）屏幕上优先使用 DOM，确保文字锐利不裁切；在 1x 屏幕上使用 WebGL 加速。
            </p>
          </div>
          <div className="flex flex-col gap-1">
            <Row label="终端鼠标">
              <Segmented
                ariaLabel="终端鼠标模式"
                value={mouseMode}
                onChange={pickMouseMode}
                options={[
                  { value: 'select', label: '文本选择' },
                  { value: 'native', label: '原生透传' },
                ]}
              />
            </Row>
            <p className="text-muted-foreground text-xs leading-relaxed">「文本选择」方便直接拖选复制；「原生透传」将点击和滚轮交给应用。</p>
          </div>
          <Row label="终端字号">
            <div className="flex items-center gap-1">
              <Button variant="outline" size="icon" className="size-7" onClick={() => bumpFont(-1)} aria-label="字号减小">
                −
              </Button>
              <span className="w-10 text-center text-xs tabular-nums">{font}px</span>
              <Button variant="outline" size="icon" className="size-7" onClick={() => bumpFont(1)} aria-label="字号增大">
                +
              </Button>
            </div>
          </Row>
          <GpuMetricsRow open={open} />
          <NotifySection />
          <div className="border-t pt-1.5">
            <button
              type="button"
              onClick={() => {
                setOpen(false)
                setUi({ system: true })
              }}
              className="hover:bg-accent -mx-1.5 flex w-[calc(100%+0.75rem)] items-center justify-between rounded-md px-1.5 py-1 text-left"
            >
              <span className="text-sm font-medium">版本与升级</span>
              <span className="text-muted-foreground flex items-center gap-1 text-xs tabular-nums">
                {roster?.version || '—'}
                <ChevronRight className="size-3.5" />
              </span>
            </button>
          </div>
          <p className="text-muted-foreground text-xs leading-relaxed">
            按 <kbd className="bg-muted rounded px-1">⌘K</kbd> 打开命令面板。
          </p>
        </div>
      </PopoverContent>
    </Popover>
  )
}

