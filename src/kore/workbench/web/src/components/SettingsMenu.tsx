import { useEffect, useRef, useState } from 'react'
import {
  Bell,
  Bot,
  Copy,
  Globe,
  Monitor,
  Moon,
  Palette,
  Play,
  Server,
  Settings,
  Sparkles,
  Sun,
  Terminal,
  Trash2,
  Upload,
  Volume2,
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
import {
  activityStore,
  ALL_NOTIFY_SOUNDS,
  triggerActivitySound,
  useActivityStore,
  type NotifiableState,
  type NotifySoundName,
  type ToastAnchor,
} from '@/lib/activity'
import { kAudioGet, kAudioSet, kConfigGet, kConfigSet } from '@/lib/api'
import { copyText } from '@/lib/clipboard'
import { formatChordForDisplay, keybindingsStore, useKeybindings } from '@/lib/keybindings'
import {
  canNotify,
  requestNotifyPermission,
  setNotifySettings,
  useNotifySettings,
} from '@/lib/notify'
import { paneStore, usePaneState } from '@/lib/pane/store'
import type { ChromeVisibility, DockPosition, FillProgramColorsMode, LayoutDensity } from '@/lib/pane/types'
import {
  rexTermSettings,
  type RexCursorShader,
  type RexOsc52ReadPolicy,
  type RexOsc52WritePolicy,
  type RexTerminalThemeMeta,
} from '@/lib/rex-term-bridge'
import { useRosterCtx } from '@/lib/roster-context'
import {
  fontGet,
  fontSet,
  mouseModeGet,
  mouseModeSet,
  rendererGet,
  rendererSet,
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
  { v: 'dark', label: '深色', desc: 'Soft Onyx', icon: Moon },
  { v: 'auto', label: '跟随系统', desc: '自动切换', icon: Monitor },
]

const RENDERERS: Array<{ v: Renderer; label: string }> = [
  { v: 'auto', label: '自动' },
  { v: 'dom', label: 'DOM' },
  { v: 'webgl', label: 'WebGL' },
]

const CURSOR_SHADERS: Array<{ v: RexCursorShader; label: string }> = [
  { v: 'off', label: '关闭' },
  { v: 'warp', label: 'Warp' },
  { v: 'sweep', label: 'Sweep' },
  { v: 'comet', label: 'Comet' },
  { v: 'blaze', label: 'Blaze' },
  { v: 'gradient', label: 'Gradient' },
]

const TOAST_ANCHORS: Array<{ id: ToastAnchor; label: string }> = [
  { id: 'top-left', label: '左上' },
  { id: 'top-center', label: '顶部居中' },
  { id: 'top-right', label: '右上' },
  { id: 'bottom-left', label: '左下' },
  { id: 'bottom-center', label: '底部居中' },
  { id: 'bottom-right', label: '右下' },
]

const MATRIX_STATES: Array<{ id: NotifiableState; label: string; desc: string }> = [
  { id: 'blocked', label: 'Blocked 阻塞', desc: '权限审批、提问或认证等待' },
  { id: 'error', label: 'Error 失败', desc: '进程异常退出或错误上报' },
  { id: 'done', label: 'Done 完成', desc: '任务或 Agent 回合结束' },
  { id: 'working', label: 'Working 运行', desc: '长任务执行中与进度更新' },
]

function SettingRow({
  label,
  desc,
  children,
}: {
  label: string
  desc?: React.ReactNode
  children: React.ReactNode
}) {
  return (
    <div className="flex flex-col items-start gap-2 py-3 first:pt-0 last:pb-0 sm:flex-row sm:items-center sm:justify-between sm:gap-4">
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
  ariaLabel,
}: {
  checked: boolean
  onChange: (v: boolean) => void
  disabled?: boolean
  ariaLabel: string
}) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={ariaLabel}
      disabled={disabled}
      onClick={() => onChange(!checked)}
      className={cn(
        'relative h-5.5 w-10 shrink-0 rounded-full border transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring',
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
  const onKeyDown = (e: React.KeyboardEvent<HTMLDivElement>) => {
    if (e.key !== 'ArrowLeft' && e.key !== 'ArrowRight') return
    e.preventDefault()
    const idx = THEMES.findIndex((t) => t.v === value)
    const nextIdx =
      e.key === 'ArrowRight'
        ? (idx + 1) % THEMES.length
        : (idx - 1 + THEMES.length) % THEMES.length
    onChange(THEMES[nextIdx].v)
  }
  return (
    <div
      role="radiogroup"
      aria-label="外观主题"
      onKeyDown={onKeyDown}
      className="grid grid-cols-3 gap-2.5"
    >
      {THEMES.map(({ v, label, desc, icon: Icon }) => {
        const active = value === v
        return (
          <button
            key={v}
            type="button"
            role="radio"
            aria-checked={active}
            tabIndex={active ? 0 : -1}
            onClick={() => onChange(v)}
            className={cn(
              'flex flex-col items-start gap-2 rounded-xl border p-3 text-left transition-all focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring',
              active
                ? 'border-foreground/35 bg-foreground/[0.06] ring-1 ring-foreground/15'
                : 'border-border/70 bg-card/50 hover:border-foreground/20 hover:bg-accent/40',
            )}
          >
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
                      ? 'bg-[#111114]'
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
      <Switch checked={!!on} disabled={on === null} onChange={flip} ariaLabel="GPU 指标采集" />
    </SettingRow>
  )
}

function NotifySettingsSection() {
  const s = useNotifySettings()
  const act = useActivityStore()
  const supported = canNotify()
  const [vol, setVol] = useState(() => rexTermSettings.soundVolumeGet())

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
    <div className="flex flex-col gap-5">
      {/* REX-45: 4-state x 4-channel Notification & Sound Matrix */}
      <div className="flex flex-col gap-2.5">
        <div>
          <div className="text-[13.5px] font-medium text-foreground">
            4×4 状态通知与音效矩阵 (OSC 7501)
          </div>
          <p className="mt-0.5 text-xs text-muted-foreground">
            为 Blocked / Error / Done / Working 独立配置标签角标、系统桌面通知、Favicon 计数与 7 种定制音效。
          </p>
        </div>

        <div className="overflow-x-auto rounded-[12px] border border-border/65">
          <table className="w-full text-left text-xs">
            <thead className="border-b border-border/60 bg-foreground/[0.025] text-[11px] text-muted-foreground">
              <tr>
                <th className="px-3 py-2 font-medium">状态</th>
                <th className="px-2 py-2 text-center font-medium">标签</th>
                <th className="px-2 py-2 text-center font-medium">桌面</th>
                <th className="px-2 py-2 text-center font-medium">角标</th>
                <th className="px-2.5 py-2 font-medium">提示音</th>
              </tr>
            </thead>
            <tbody className="divide-y divide-border/50">
              {MATRIX_STATES.map((st) => {
                const row = act.matrix[st.id]
                return (
                  <tr key={st.id} className="hover:bg-foreground/[0.02]">
                    <td className="px-3 py-2">
                      <div className="font-medium text-foreground">{st.label}</div>
                      <div className="text-[10.5px] text-muted-foreground">{st.desc}</div>
                    </td>
                    <td className="px-2 py-2 text-center">
                      <input
                        type="checkbox"
                        aria-label={`${st.label} 标签角标`}
                        checked={row.tabBadge}
                        onChange={(e) =>
                          activityStore.updateStateChannel(st.id, { tabBadge: e.target.checked })
                        }
                        className="accent-[var(--claude)] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
                      />
                    </td>
                    <td className="px-2 py-2 text-center">
                      <input
                        type="checkbox"
                        aria-label={`${st.label} 桌面通知`}
                        checked={row.webNotify}
                        disabled={!supported}
                        onChange={(e) => {
                          if (e.target.checked) void requestNotifyPermission()
                          activityStore.updateStateChannel(st.id, { webNotify: e.target.checked })
                        }}
                        className="accent-[var(--claude)] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
                      />
                    </td>
                    <td className="px-2 py-2 text-center">
                      <input
                        type="checkbox"
                        aria-label={`${st.label} Favicon 角标`}
                        checked={row.faviconBadge}
                        onChange={(e) =>
                          activityStore.updateStateChannel(st.id, { faviconBadge: e.target.checked })
                        }
                        className="accent-[var(--claude)] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
                      />
                    </td>
                    <td className="px-2.5 py-2">
                      <div className="flex items-center gap-1">
                        <select
                          aria-label={`${st.label} 提示音`}
                          value={row.sound}
                          onChange={(e) => {
                            const next = e.target.value as NotifySoundName
                            activityStore.updateStateChannel(st.id, { sound: next })
                            if (next !== 'none') triggerActivitySound(next, vol)
                          }}
                          className="h-7 rounded-md border border-border/70 bg-background px-1.5 text-[11px] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
                        >
                          {ALL_NOTIFY_SOUNDS.map((snd) => (
                            <option key={snd.id} value={snd.id}>
                              {snd.label}
                            </option>
                          ))}
                        </select>
                        {row.sound !== 'none' && (
                          <button
                            type="button"
                            onClick={() => triggerActivitySound(row.sound, vol)}
                            aria-label={`试听 ${st.label} 提示音`}
                            title="试听音效"
                            className="text-muted-foreground hover:text-foreground flex size-6 items-center justify-center rounded-full hover:bg-foreground/[0.08] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
                          >
                            <Play className="size-3" />
                          </button>
                        )}
                      </div>
                    </td>
                  </tr>
                )
              })}
            </tbody>
          </table>
        </div>

        {/* Global sound volume + behavior switches */}
        <div className="divide-y divide-border/60">
          <SettingRow label="全局提示音音量" desc="控制 7 种定制 Web Audio 合成音效的播放音量。">
            <div className="flex items-center gap-2">
              <Volume2 className="size-3.5 text-muted-foreground" />
              <input
                type="range"
                aria-label="全局提示音音量"
                min={0}
                max={100}
                value={Math.round(vol * 100)}
                onChange={(e) => {
                  const next = Number(e.target.value) / 100
                  setVol(rexTermSettings.soundVolumeSet(next))
                }}
                className="w-24 accent-[var(--claude)] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
              />
              <span className="w-9 text-right font-mono text-xs tabular-nums">
                {Math.round(vol * 100)}%
              </span>
            </div>
          </SettingRow>

          <SettingRow
            label="阻塞/失败图标弹跳动效"
            desc="在 Activity Mode 中用轻柔弹跳提示阻塞项（系统启用减少动效时自动关闭）。"
          >
            <Switch
              ariaLabel="阻塞/失败图标弹跳动效"
              checked={act.matrix.animateBlockedTabs}
              onChange={(v) => activityStore.updateMatrix({ animateBlockedTabs: v })}
            />
          </SettingRow>

          <SettingRow
            label="关闭忙碌进程前确认 (Ask Before Closing)"
            desc="关闭包含运行中、阻塞或未读会话的窗格时弹出进程清单并支持点击直跳。"
          >
            <Switch
              ariaLabel="关闭忙碌进程前确认"
              checked={act.matrix.askBeforeClosingBusy}
              onChange={(v) => activityStore.updateMatrix({ askBeforeClosingBusy: v })}
            />
          </SettingRow>

          <SettingRow label="应用内 Toast 停靠方位 (6 方位)" desc="选择操作反馈与远程 URL 提示的弹出位置。">
            <div className="grid grid-cols-3 gap-1">
              {TOAST_ANCHORS.map((a) => (
                <button
                  key={a.id}
                  type="button"
                  onClick={() => {
                    activityStore.updateMatrix({ toastAnchor: a.id })
                    toast('Toast 停靠方位已更新', { description: a.label })
                  }}
                  className={cn(
                    'rounded-md border px-2 py-1 text-[10.5px] transition-colors',
                    act.matrix.toastAnchor === a.id
                      ? 'border-foreground/40 bg-foreground text-background font-medium'
                      : 'border-border/60 text-muted-foreground hover:text-foreground',
                  )}
                >
                  {a.label}
                </button>
              ))}
            </div>
          </SettingRow>
        </div>
      </div>

      {/* Legacy + Server Push Channels */}
      <div className="divide-y divide-border/60 border-t border-border/60 pt-3">
        <SettingRow
          label="浏览器通知总开关"
          desc={
            supported
              ? '当会话需要你回复或任务完成时弹出系统通知。'
              : '需安全上下文：从 127.0.0.1 / localhost 或 HTTPS 打开后可用。'
          }
        >
          <Switch
            ariaLabel="浏览器通知总开关"
            checked={s.browser && supported}
            disabled={!supported}
            onChange={toggleBrowser}
          />
        </SettingRow>
        <SettingRow label="兼容提示音" desc="为未上报 OSC 7501 的传统会话播放状态提示音。">
          <Switch
            ariaLabel="兼容提示音"
            checked={s.sound}
            onChange={(v) => setNotifySettings({ sound: v })}
          />
        </SettingRow>
        <SettingRow label="兼容通知事件" desc="选择传统会话触发提醒的状态。">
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
    </div>
  )
}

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

export function SettingsDialog() {
  const { roster } = useRosterCtx()
  const pane = usePaneState()
  const kb = useKeybindings()
  const mobile = useIsMobile()
  const { settingsOpen: open, settingsTab: tab } = useUi()
  const setOpen = (v: boolean) => setUi({ settingsOpen: v })
  const setTab = (next: SettingsTab) => setUi({ settingsTab: next })

  const cmdHint = (commandId: string, fallback = '') => {
    const binding = keybindingsStore.getBindingForCommand(commandId)
    return binding ? formatChordForDisplay(binding) : fallback
  }
  const cycleDockKey = cmdHint('chrome.cycle_dock')
  const peekChromeKey = cmdHint('chrome.peek')
  const peekHeaderKey = cmdHint('chrome.peek_header')
  const undoCloseKey = cmdHint('pane.undo_close')
  const paletteKey = cmdHint('palette.open')
  const activityKey = cmdHint('activity.toggle')
  const shortcutsKey = cmdHint('shortcuts.toggle')
  void kb.version

  const [theme, setThemeState] = useState<Theme>(getTheme)
  const [renderer, setRendererState] = useState<Renderer>(rendererGet)
  const [mouseMode, setMouseModeState] = useState<MouseMode>(mouseModeGet)
  const [font, setFontState] = useState<number>(fontGet)

  // REX terminal & theme settings
  const [termThemeId, setTermThemeId] = useState(() => rexTermSettings.themeIdGet())
  const [termThemes, setTermThemes] = useState<RexTerminalThemeMeta[]>(() =>
    rexTermSettings.listThemes(),
  )
  const [themeQuery, setThemeQuery] = useState('')
  const [forcePalette, setForcePalette] = useState(() => rexTermSettings.forceThemePaletteGet())
  const [minContrast, setMinContrast] = useState(() => rexTermSettings.minContrastGet())
  const [cursorShader, setCursorShader] = useState<RexCursorShader>(() =>
    rexTermSettings.cursorShaderGet(),
  )
  const [cursorThickness, setCursorThickness] = useState(() =>
    rexTermSettings.cursorThicknessGet(),
  )
  const [cursorRounded, setCursorRounded] = useState(() => rexTermSettings.cursorRoundedGet())
  const [copySheen, setCopySheen] = useState(() => rexTermSettings.copySheenGet())
  const [predictiveEcho, setPredictiveEcho] = useState(() => rexTermSettings.predictiveEchoGet())
  const [undoSecs, setUndoSecs] = useState(() => rexTermSettings.undoableForSecsGet())
  const [osc52WritePolicy, setOsc52WritePolicy] = useState<RexOsc52WritePolicy>(() =>
    rexTermSettings.osc52WritePolicyGet(),
  )
  const [osc52ReadPolicy, setOsc52ReadPolicy] = useState<RexOsc52ReadPolicy>(() =>
    rexTermSettings.osc52ReadPolicyGet(),
  )
  const [remoteAudioOn, setRemoteAudioOn] = useState(false)
  const fileInputRef = useRef<HTMLInputElement>(null)

  useEffect(() => subscribeTheme(() => setThemeState(getTheme())), [])

  useEffect(() => {
    if (!open) return
    setThemeState(getTheme())
    setMouseModeState(mouseModeGet())
    setRendererState(rendererGet())
    setFontState(fontGet())
    setTermThemeId(rexTermSettings.themeIdGet())
    setTermThemes(rexTermSettings.listThemes())
    setForcePalette(rexTermSettings.forceThemePaletteGet())
    setMinContrast(rexTermSettings.minContrastGet())
    setCursorShader(rexTermSettings.cursorShaderGet())
    setCursorThickness(rexTermSettings.cursorThicknessGet())
    setCursorRounded(rexTermSettings.cursorRoundedGet())
    setCopySheen(rexTermSettings.copySheenGet())
    setPredictiveEcho(rexTermSettings.predictiveEchoGet())
    setUndoSecs(rexTermSettings.undoableForSecsGet())
    setOsc52WritePolicy(rexTermSettings.osc52WritePolicyGet())
    setOsc52ReadPolicy(rexTermSettings.osc52ReadPolicyGet())
    void kAudioGet()
      .then((res) => setRemoteAudioOn(Boolean(res?.enabled)))
      .catch(() => {})
  }, [open])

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
    const next = rendererSet(v)
    setRendererState(next)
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

  const handleImportThemeFile = async (file: File) => {
    const raw = await file.text()
    const isIterm = file.name.toLowerCase().endsWith('.itermcolors') || raw.includes('<plist')
    const baseName = file.name.replace(/\.(itermcolors|ghostty|conf|txt)$/i, '')
    const parsed = rexTermSettings.importThemeText(
      raw,
      isIterm ? 'itermcolors' : 'ghostty',
      baseName || undefined,
    )
    if (!parsed) {
      toast.error('无法解析主题文件', {
        description: '支持 Ghostty 配色文件（background/foreground/palette）或 iTerm2 .itermcolors XML',
      })
      return
    }
    setTermThemes(rexTermSettings.listThemes())
    setTermThemeId(parsed.id)
    toast.success('已导入并应用主题', { description: parsed.name })
  }

  const normalizedThemeQuery = themeQuery.trim().toLowerCase()
  const showAutoThemeTile =
    !normalizedThemeQuery ||
    'auto 跟随系统浅/深 跟随外观 light dark'.includes(normalizedThemeQuery)
  const filteredThemes = normalizedThemeQuery
    ? termThemes.filter((t) =>
        `${t.name} ${t.id} ${t.mode}`.toLowerCase().includes(normalizedThemeQuery),
      )
    : termThemes

  const handleDeleteCustomTheme = (t: RexTerminalThemeMeta) => {
    rexTermSettings.deleteCustomTheme(t.id)
    setTermThemes(rexTermSettings.listThemes())
    setTermThemeId(rexTermSettings.themeIdGet())
    toast('已删除自定义主题', { description: t.name })
  }

  const onTabNavKeyDown = (e: React.KeyboardEvent<HTMLElement>, orientation: 'horizontal' | 'vertical') => {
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

  const migrationPrompt =
    '帮我将现有的 ~/.tmux.conf、Ghostty 或 Zellij 快捷键/主题配置迁移到 Kore 快捷键与主题规范，并运行 `kore skill setup --agent all` 配置 Agent 技能。'

  const appearanceSection = (
    <div className="flex flex-col gap-5">
      <div className="flex flex-col gap-2.5">
        <div>
          <div className="text-[13.5px] font-medium text-foreground">壳体外观主题</div>
          <p className="mt-0.5 text-xs text-muted-foreground">
            深色模式遵循 Soft Onyx 契约：非焦点窗格始终保持 100% 全亮度，统一 1px 聚焦边框。
          </p>
        </div>
        <ThemeCards value={theme} onChange={pickTheme} />
      </div>

      {/* REX-42: 4-position Chrome, Visibility, Density & Fill-with-program-colors */}
      <div className="divide-y divide-border/60 border-t border-border/60 pt-3">
        <SettingRow
          label={`工作区栏停靠方位${cycleDockKey ? ` (${cycleDockKey})` : ''}`}
          desc="支持左、右竖向侧栏或顶部、底部横向标签条。"
        >
          <Segmented<DockPosition>
            ariaLabel="工作区栏停靠方位"
            value={pane.dockPosition}
            onChange={(v) => paneStore.setDockPosition(v)}
            options={[
              { value: 'left', label: '左' },
              { value: 'top', label: '上' },
              { value: 'right', label: '右' },
              { value: 'bottom', label: '下' },
            ]}
          />
        </SettingRow>

        <SettingRow
          label={`工作区栏显隐${peekChromeKey ? ` (${peekChromeKey} 偷瞄)` : ''}`}
          desc="悬停模式在移至屏幕边缘时自动展开。"
        >
          <Segmented<ChromeVisibility>
            ariaLabel="工作区栏显隐"
            value={pane.chromeVisibility}
            onChange={(v) => paneStore.setChromeVisibility(v)}
            options={[
              { value: 'always', label: '常显' },
              { value: 'hover', label: '悬停' },
              { value: 'hidden', label: '隐藏' },
            ]}
          />
        </SettingRow>

        <SettingRow
          label={`窗格顶栏显隐${peekHeaderKey ? ` (${peekHeaderKey})` : ''}`}
          desc="控制每个分屏顶部的程序图标与操作栏。"
        >
          <Segmented<ChromeVisibility>
            ariaLabel="窗格顶栏显隐"
            value={pane.paneHeaderVisibility}
            onChange={(v) => paneStore.setPaneHeaderVisibility(v)}
            options={[
              { value: 'always', label: '常显' },
              { value: 'hover', label: '悬停' },
              { value: 'hidden', label: '隐藏' },
            ]}
          />
        </SettingRow>

        <SettingRow label="窗格卡片密度" desc="Comfortable 采用 10px 圆角卡片，Compact 采用极简细分割线。">
          <Segmented<LayoutDensity>
            ariaLabel="窗格卡片密度"
            value={pane.density}
            onChange={(v) => paneStore.setDensity(v)}
            options={[
              { value: 'comfortable', label: 'Comfortable' },
              { value: 'compact', label: 'Compact' },
            ]}
          />
        </SettingRow>

        <SettingRow
          label="自动均分窗格 (保留手拖比例)"
          desc="新增或关闭分屏时自动按窗格数均分剩余空间，同时保留你手动拖拽调整过的分割线比例。"
        >
          <Switch
            ariaLabel="自动均分窗格 (保留手拖比例)"
            checked={pane.autoBalance}
            onChange={(v) => paneStore.setAutoBalance(v)}
          />
        </SettingRow>

        <SettingRow
          label="程序背景色融合 (Fill with program colors)"
          desc="将 Neovim/TUI 报告的背景色无缝延展至窗格卡片内边距。"
        >
          <Segmented<FillProgramColorsMode>
            ariaLabel="程序背景色融合"
            value={pane.fillProgramColors}
            onChange={(v) => paneStore.setFillProgramColors(v)}
            options={[
              { value: 'off', label: '关闭' },
              { value: 'auto', label: '自动' },
              { value: 'always', label: '始终' },
            ]}
          />
        </SettingRow>

        {pane.fillProgramColors !== 'off' && (
          <SettingRow label="同步染色窗格顶栏 (Include pane header)" desc="开启后顶栏与终端程序背景融为一体。">
            <Switch
              ariaLabel="同步染色窗格顶栏"
              checked={pane.fillIncludeHeader}
              onChange={(v) => paneStore.setFillIncludeHeader(v)}
            />
          </SettingRow>
        )}
      </div>

      {/* REX-40: 41+ Terminal Themes + Ghostty / .itermcolors Importer */}
      <div className="flex flex-col gap-2.5 border-t border-border/60 pt-4">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div>
            <div className="text-[13.5px] font-medium text-foreground">
              终端配色主题库 ({termThemes.length})
            </div>
            <p className="mt-0.5 text-xs text-muted-foreground">
              内置 Merino / Tokyo Night / Catppuccin 等 41 套主题，支持导入 Ghostty 与 .itermcolors。
            </p>
          </div>
          <div className="flex items-center gap-1.5">
            <input
              ref={fileInputRef}
              type="file"
              aria-label="导入终端主题文件"
              accept=".itermcolors,.ghostty,.conf,.txt,*"
              className="hidden"
              onChange={(e) => {
                const file = e.target.files?.[0]
                if (file) void handleImportThemeFile(file)
                e.target.value = ''
              }}
            />
            <Button
              size="sm"
              variant="outline"
              className="h-7.5 rounded-full text-xs"
              onClick={() => fileInputRef.current?.click()}
            >
              <Upload className="size-3" />
              <span>导入 Ghostty / .itermcolors</span>
            </Button>
          </div>
        </div>

        <input
          value={themeQuery}
          onChange={(e) => setThemeQuery(e.target.value)}
          aria-label="筛选终端配色主题"
          placeholder="筛选主题名（如 auto、merino、tokyo、catppuccin、light）…"
          className="h-8 rounded-lg border border-border/70 bg-foreground/[0.03] px-3 text-xs focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
        />

        <div className="scrollbar-sleek mt-1 grid max-h-[210px] grid-cols-2 gap-1.5 overflow-y-auto border-t border-border/40 pt-2 pr-1 pb-4 sm:grid-cols-3">
          {showAutoThemeTile && (
            <button
              type="button"
              onClick={() => {
                rexTermSettings.themeIdSet('auto')
                setTermThemeId('auto')
              }}
              className={cn(
                'flex items-center gap-2 rounded-[10px] border px-2.5 py-2 text-left text-xs transition-all focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring',
                termThemeId === 'auto'
                  ? 'border-foreground/45 bg-foreground/[0.07] ring-1 ring-foreground/20'
                  : 'border-border/60 bg-card/40 hover:border-foreground/20',
              )}
            >
              <span
                className="flex size-5 shrink-0 items-center justify-center rounded-md border border-black/15 font-mono text-[9px] font-bold"
                style={{
                  background: 'linear-gradient(135deg, #f5f5f4 50%, #141418 50%)',
                }}
              >
                <span className="text-[var(--claude)]">A</span>
              </span>
              <span className="min-w-0 flex-1 truncate font-medium text-foreground">
                跟随系统浅/深
              </span>
            </button>
          )}
          {filteredThemes.map((t) => {
            const active = termThemeId === t.id
            return (
              <div
                key={t.id}
                className={cn(
                  'group flex items-center gap-1 rounded-[10px] border transition-all',
                  active
                    ? 'border-foreground/45 bg-foreground/[0.07] ring-1 ring-foreground/20'
                    : 'border-border/60 bg-card/40 hover:border-foreground/20',
                )}
              >
                <button
                  type="button"
                  onClick={() => {
                    rexTermSettings.themeIdSet(t.id)
                    setTermThemeId(t.id)
                  }}
                  className="flex min-w-0 flex-1 items-center gap-2 rounded-[9px] px-2.5 py-2 text-left text-xs focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
                >
                  <span
                    className="flex size-5 shrink-0 items-center justify-center rounded-md border border-black/15 font-mono text-[9px] font-bold"
                    style={{ backgroundColor: t.bg, color: t.fg }}
                  >
                    <span style={{ color: t.accent }}>A</span>
                  </span>
                  <span className="min-w-0 flex-1 truncate font-medium text-foreground">
                    {t.name}
                  </span>
                </button>
                {t.custom && (
                  <button
                    type="button"
                    aria-label={`删除自定义主题 ${t.name}`}
                    title={`删除自定义主题 ${t.name}`}
                    onClick={() => handleDeleteCustomTheme(t)}
                    className="mr-1.5 flex size-6 shrink-0 items-center justify-center rounded-md text-muted-foreground transition-colors hover:bg-[var(--bad-bg)] hover:text-[var(--bad)] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
                  >
                    <Trash2 className="size-3" />
                  </button>
                )}
              </div>
            )
          })}
        </div>
      </div>

      {/* REX-48: Onboarding Theme Import & Agent-Assisted Config Migration Card */}
      <div className="rounded-[14px] border border-border/65 bg-foreground/[0.025] p-3.5">
        <div className="flex items-center gap-1.5 text-xs font-semibold text-foreground">
          <Sparkles className="size-3.5 text-[var(--claude)]" />
          <span>从 Ghostty / tmux / Zellij / Windows Terminal 迁移</span>
        </div>
        <p className="mt-1 text-[11.5px] leading-relaxed text-muted-foreground">
          主题配色可直接点击上方导入按钮原生解析；快捷键与复杂复用器配置推荐交由 Claude Code / Codex / OpenCode / Pi 协助迁移：
        </p>
        <div className="mt-2 flex items-center gap-2">
          <Button
            size="sm"
            variant="outline"
            className="h-7 rounded-full text-[11px]"
            onClick={() => {
              void copyText(migrationPrompt).then(
                (ok) => ok && toast.success('已复制 Agent 迁移提示词'),
              )
            }}
          >
            <Copy className="size-3" />
            <span>复制 Agent 迁移提示词</span>
          </Button>
          <Button
            size="sm"
            variant="ghost"
            className="h-7 rounded-full text-[11px]"
            onClick={() => fileInputRef.current?.click()}
          >
            <Upload className="size-3" />
            <span>导入主题文件</span>
          </Button>
        </div>
      </div>
    </div>
  )

  const terminalSection = (
    <div className="divide-y divide-border/60">
      <SettingRow
        label="终端渲染器"
        desc="「自动」在支持 WebGL2 的屏幕（含 HiDPI/Retina）启用 GPU 加速，故障时优雅降级。"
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
        desc="「原生透传」支持按住 Shift 临时框选复制；「文本选择」默认直接拖选复制。"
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

      <SettingRow
        label="Force Theme Palette"
        desc="将 TUI 输出的 256 色 / 真彩色重映射至当前所选主题色板。"
      >
        <Switch
          ariaLabel="Force Theme Palette"
          checked={forcePalette}
          onChange={(v) => setForcePalette(rexTermSettings.forceThemePaletteSet(v))}
        />
      </SettingRow>

      <SettingRow
        label="最小文本对比度保护"
        desc="自动提亮/加深低对比度前景色（1.0 = 关闭，推荐 4.5 WCAG AA）。"
      >
        <div className="flex items-center gap-2">
          <input
            type="range"
            aria-label="最小文本对比度保护"
            min={10}
            max={70}
            step={5}
            value={Math.round(minContrast * 10)}
            onChange={(e) =>
              setMinContrast(rexTermSettings.minContrastSet(Number(e.target.value) / 10))
            }
            className="w-24 accent-[var(--claude)] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
          />
          <span className="w-9 text-right font-mono text-xs tabular-nums">
            {minContrast <= 1 ? '关闭' : `${minContrast.toFixed(1)}`}
          </span>
        </div>
      </SettingRow>

      <SettingRow label="光标拖尾着色器 (Cursor Shader)" desc="开启丝滑光标格间滑行与拖尾视觉效果。">
        <select
          aria-label="光标拖尾着色器"
          value={cursorShader}
          onChange={(e) =>
            setCursorShader(rexTermSettings.cursorShaderSet(e.target.value as RexCursorShader))
          }
          className="h-8 rounded-lg border border-border/75 bg-background px-2.5 text-xs focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
        >
          {CURSOR_SHADERS.map((s) => (
            <option key={s.v} value={s.v}>
              {s.label}
            </option>
          ))}
        </select>
      </SettingRow>

      <SettingRow
        label="光标粗细 (0.5–3px)"
        desc="自定义光标描边与竖线厚度。"
      >
        <div className="flex items-center gap-2">
          <input
            type="range"
            aria-label="光标粗细"
            min={5}
            max={30}
            step={5}
            value={Math.round(cursorThickness * 10)}
            onChange={(e) =>
              setCursorThickness(rexTermSettings.cursorThicknessSet(Number(e.target.value) / 10))
            }
            className="w-24 accent-[var(--claude)] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
          />
          <span className="w-10 text-right font-mono text-xs tabular-nums">
            {cursorThickness.toFixed(1)}px
          </span>
        </div>
      </SettingRow>

      <SettingRow
        label="圆角光标 (Rounded Cursor)"
        desc="为终端光标渲染柔和圆角边缘。"
      >
        <Switch
          ariaLabel="圆角光标"
          checked={cursorRounded}
          onChange={(v) => setCursorRounded(rexTermSettings.cursorRoundedSet(v))}
        />
      </SettingRow>

      <SettingRow
        label="OSC 52 剪贴板权限"
        desc="分别控制远端程序写入剪贴板与读取剪贴板的权限，支持一键恢复安全默认值。"
      >
        <div className="flex flex-wrap items-center justify-start gap-1.5 sm:justify-end">
          <select
            aria-label="OSC 52 写入权限"
            value={osc52WritePolicy}
            onChange={(e) =>
              setOsc52WritePolicy(
                rexTermSettings.osc52WritePolicySet(e.target.value as RexOsc52WritePolicy),
              )
            }
            className="h-7.5 rounded-lg border border-border/75 bg-background px-2 text-[11px] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
          >
            <option value="ask">写入：每次询问</option>
            <option value="allow">写入：始终允许</option>
            <option value="deny">写入：拒绝</option>
          </select>
          <select
            aria-label="OSC 52 读取权限"
            value={osc52ReadPolicy}
            onChange={(e) =>
              setOsc52ReadPolicy(
                rexTermSettings.osc52ReadPolicySet(e.target.value as RexOsc52ReadPolicy),
              )
            }
            className="h-7.5 rounded-lg border border-border/75 bg-background px-2 text-[11px] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
          >
            <option value="deny">读取：默认拒绝</option>
            <option value="ask">读取：每次询问</option>
          </select>
          <Button
            size="sm"
            variant="outline"
            className="h-7.5 rounded-full px-2.5 text-[11px]"
            onClick={() => {
              rexTermSettings.osc52PolicyReset()
              setOsc52WritePolicy(rexTermSettings.osc52WritePolicyGet())
              setOsc52ReadPolicy(rexTermSettings.osc52ReadPolicyGet())
              toast.success('已重置 OSC 52 剪贴板权限策略')
            }}
          >
            重置
          </Button>
        </div>
      </SettingRow>

      <SettingRow
        label="复制微光动效 (Selection Copy Sheen)"
        desc="复制终端选区时触发一次高光扫过反馈。"
      >
        <Switch
          ariaLabel="复制微光动效"
          checked={copySheen}
          onChange={(v) => setCopySheen(rexTermSettings.copySheenSet(v))}
        />
      </SettingRow>

      <SettingRow
        label="规范行预测本地回显"
        desc="高延迟链路上仅在普通 Shell 行编辑时本地预测回显（进入 Vim/TUI 自动关闭）。"
      >
        <Switch
          ariaLabel="规范行预测本地回显"
          checked={predictiveEcho}
          onChange={(v) => setPredictiveEcho(rexTermSettings.predictiveEchoSet(v))}
        />
      </SettingRow>

      <SettingRow
        label="关闭后悔期 (Undo Close 0–300s)"
        desc={`关闭窗格后在服务端继续存活的缓冲秒数${undoCloseKey ? `，按 ${undoCloseKey} 可无损复活活进程` : ''}（0 = 立即关闭）。`}
      >
        <div className="flex items-center gap-2">
          <input
            type="range"
            aria-label="关闭后悔期秒数"
            min={0}
            max={300}
            step={15}
            value={undoSecs}
            onChange={(e) => setUndoSecs(rexTermSettings.undoableForSecsSet(Number(e.target.value)))}
            className="w-24 accent-[var(--claude)] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
          />
          <span className="w-10 text-right font-mono text-xs tabular-nums">
            {undoSecs === 0 ? '关闭' : `${undoSecs}s`}
          </span>
        </div>
      </SettingRow>

      <SettingRow
        label="实验性远端语音块 (AUDIO_PCM)"
        desc={
          <>
            启用{' '}
            <code className="rounded bg-muted px-1 py-0.5 font-mono text-[11px] text-foreground">
              /api/kore/audio
            </code>{' '}
            16kHz PCM 语音通道，用于移动端 Push-to-Talk 语音编程。
          </>
        }
      >
        <Switch
          ariaLabel="实验性远端语音块"
          checked={remoteAudioOn}
          onChange={(v) => {
            setRemoteAudioOn(v)
            void kAudioSet(v).catch(() => {
              setRemoteAudioOn(!v)
              toast.error('当前服务端暂不支持远端音频通道')
            })
          }}
        />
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
          快捷提示：按{' '}
          <kbd className="rounded-md border border-border/70 bg-foreground/[0.05] px-1.5 py-0.5 font-mono text-[10.5px]">
            {paletteKey || formatChordForDisplay('mod+k')}
          </kbd>{' '}
          打开命令面板，按{' '}
          <kbd className="rounded-md border border-border/70 bg-foreground/[0.05] px-1.5 py-0.5 font-mono text-[10.5px]">
            {activityKey || formatChordForDisplay('mod+.')}
          </kbd>{' '}
          进入 Activity Mode，按{' '}
          <kbd className="rounded-md border border-border/70 bg-foreground/[0.05] px-1.5 py-0.5 font-mono text-[10.5px]">
            {shortcutsKey || formatChordForDisplay('mod+/')}
          </kbd>{' '}
          查看全部快捷键。
        </div>
      )}
    </div>
  )

  const activeSectionNode = (
    <>
      {tab === 'appearance' && appearanceSection}
      {tab === 'agents' && <AgentProfilesSettings />}
      {tab === 'terminal' && terminalSection}
      {tab === 'notifications' && <NotifySettingsSection />}
      {tab === 'remote' && <RemoteAccessSettings />}
      {tab === 'system' && systemSection}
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
            className="w-[min(760px,calc(100vw-16px))] max-w-[min(760px,calc(100vw-16px))] gap-0 overflow-hidden rounded-[20px] p-0 sm:max-w-[min(760px,calc(100vw-16px))]"
          >
            <DialogTitle className="sr-only">设置</DialogTitle>
            <DialogDescription className="sr-only">
              配置 Kore 外观主题、多 Agent 实例、终端显示、通知提醒与集群系统选项
            </DialogDescription>
            <div className="flex h-[min(600px,90dvh)] min-h-0">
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
          className="fixed inset-0 z-50 flex items-end bg-black/60 backdrop-blur-[2px]"
          onMouseDown={(e) => {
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
