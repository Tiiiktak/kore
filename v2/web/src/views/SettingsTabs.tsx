import { useState, type ReactNode } from 'react'
import { Database, Download, Loader2, Moon, RefreshCw, Sun, Trash2, Volume2 } from 'lucide-react'
import { toast } from 'sonner'
import { getActiveSessionView } from '@/core/objectModel'
import { appStore, useAppStore } from '@/core/store'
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

const SHORTCUTS: Array<{ keys: string[]; alt?: string; desc: string }> = [
  { keys: ['⌘', 'K'], alt: '⇧⌘P', desc: '命令面板与窗口/会话跳转' },
  { keys: ['⌘', 'D'], alt: '⌘\\', desc: '向右分屏新建终端' },
  { keys: ['⇧', '⌘', 'D'], alt: '⇧⌘\\', desc: '向下分屏新建终端' },
  { keys: ['⌘', 'T'], desc: '在当前会话新建窗口 (Tab)' },
  { keys: ['⌘', 'W'], desc: '关闭当前面板（可撤销）' },
  { keys: ['⇧', '⌘', 'Z'], desc: '撤销关闭（面板 / 窗口 / 会话）' },
  { keys: ['⇧', '⌘', '↩'], desc: '最大化 / 还原当前面板' },
  { keys: ['⌘', 'F'], desc: '当前终端内容搜索' },
  { keys: ['⌘', 'B'], desc: '展开 / 折叠侧边栏' },
  { keys: ['Alt', '← / →'], desc: '焦点历史后退 / 前进' },
  { keys: ['⌘', '⌥', '←↑↓→'], desc: '按方向切换相邻终端面板' },
  { keys: ['⌘', '[ / ]'], desc: '切换到上一个 / 下一个面板' },
  { keys: ['⇧', '⌘', '[ / ]'], desc: '切换到上一个 / 下一个窗口' },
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
      toast.success('已同步最新 v2.1 会话与节点状态')
    } catch {
      toast.error('同步失败，请检查网络连接')
    } finally {
      setSyncing(false)
    }
  }

  async function handleClearCache() {
    setClearing(true)
    try {
      await appStore.resetLocalCache()
      setConfirmClear(false)
      toast.success('本地 IndexedDB 缓存已清理')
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
              <div className="text-[13.5px] font-medium text-foreground">壳体外观主题</div>
              <p className="mt-0.5 text-xs text-muted-foreground">
                Antigravity Onyx 双明暗主题：柔和哑光外壳配高对比焦点卡片。
              </p>
            </div>
            <div className="grid grid-cols-2 gap-2.5">
              {(
                [
                  { id: 'dark', title: '深色', desc: 'Soft Onyx（默认）', Icon: Moon },
                  { id: 'light', title: '浅色', desc: '明亮通透', Icon: Sun },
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

          <SettingSection title="工作台布局">
            <SettingRow label="窗格与列表密度" desc="Comfortable 提供宽裕呼吸感，Compact 适合大屏高密度信息。">
              <SegmentedControl<DensityMode>
                ariaLabel="窗格密度"
                value={prefs.density}
                onChange={(next) => appStore.setPrefs({ density: next })}
                options={[
                  { value: 'comfortable', label: 'Comfortable' },
                  { value: 'compact', label: 'Compact' },
                ]}
              />
            </SettingRow>
            <SettingRow label="侧边栏默认视图" desc="选择工作区树（会话与窗口）、活动状态列表或按项目目录分组。">
              <SegmentedControl<'workspace' | 'activity' | 'project'>
                ariaLabel="侧边栏分组方式"
                value={prefs.sidebarGroupBy === 'node' ? 'project' : prefs.sidebarGroupBy}
                onChange={(v) => appStore.setPrefs({ sidebarGroupBy: v })}
                options={[
                  { value: 'workspace', label: '工作区' },
                  { value: 'activity', label: '活动' },
                  { value: 'project', label: '项目' },
                ]}
              />
            </SettingRow>
          </SettingSection>
        </>
      )}

      {tab === 'terminal' && (
        <>
          <SettingSection title="字体与渲染">
            <SettingRow label="字体大小" desc="调整所有终端窗格的基础字号（11px – 20px）。">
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
            <SettingRow label="终端等宽字体">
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
            <SettingRow label="回滚缓冲区 (Scrollback)" desc="实时生效于所有已打开的终端窗格。">
              <SegmentedControl<string>
                ariaLabel="回滚缓冲区行数"
                value={String(prefs.scrollback)}
                onChange={(v) => appStore.setPrefs({ scrollback: Number(v) })}
                options={SCROLLBACK_PRESETS.map((n) => ({
                  value: String(n),
                  label: n >= 1000 ? `${n / 1000}k` : String(n),
                }))}
              />
            </SettingRow>
            <SettingRow label="光标样式" desc="即时更新终端光标渲染形态。">
              <SegmentedControl<CursorStyle>
                ariaLabel="光标样式"
                value={prefs.cursorStyle}
                onChange={(v) => appStore.setPrefs({ cursorStyle: v })}
                options={[
                  { value: 'block', label: '方块' },
                  { value: 'bar', label: '竖线' },
                  { value: 'underline', label: '下划线' },
                ]}
              />
            </SettingRow>
          </SettingSection>

          <SettingSection title="交互与默认启动">
            <SettingRow
              label={
                <span className="inline-flex items-center gap-1.5">
                  <Volume2 className="size-3.5 text-muted-foreground" />
                  <span>提示音 (Beep / 状态提醒)</span>
                </span>
              }
              desc="Agent 等待确认或刚完成任务时播放轻柔提示音。"
            >
              <ToggleSwitch
                ariaLabel="声音提示"
                checked={prefs.soundEnabled}
                onChange={(v) => appStore.setPrefs({ soundEnabled: v })}
              />
            </SettingRow>
            <SettingRow label="移动端自动折行 (Reflow)" desc="窄屏设备自适应终端列宽，避免横向滚动。">
              <ToggleSwitch
                ariaLabel="移动端自动折行"
                checked={prefs.mobileReflow}
                onChange={(v) => appStore.setPrefs({ mobileReflow: v })}
              />
            </SettingRow>
            <SettingRow label="默认目标主机">
              <select
                value={prefs.defaultNodeIp}
                onChange={(e) => appStore.setPrefs({ defaultNodeIp: e.target.value })}
                className="h-8 max-w-[200px] rounded-lg border border-border bg-background px-2 text-xs text-foreground outline-none"
              >
                <option value="">自动（主节点）</option>
                {nodes.map((n) => (
                  <option key={n.node_ip} value={n.node_ip}>
                    {appStore.nodeLabel(n.node_ip)} ({n.node_ip})
                  </option>
                ))}
              </select>
            </SettingRow>
            <SettingRow label="默认工作目录">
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
          <SettingSection title="v2.1 实时控制流遥测">
            <SettingRow
              label="会话视图与事件流状态"
              desc={
                activeProfile
                  ? `当前节点：${friendlySelfHost || activeProfile.name || activeProfile.baseUrl} · kore v${serverVersion.replace(/^v/, '')}`
                  : 'v2.1 WebSocket 控制流与会话对象模型实时同步。'
              }
            >
              <button
                type="button"
                disabled={syncing}
                onClick={() => void handleManualSync()}
                className="inline-flex h-8 items-center gap-1.5 rounded-lg border border-border bg-card px-2.5 text-xs font-medium text-foreground transition-colors hover:bg-accent disabled:opacity-50 cursor-pointer"
              >
                {syncing ? <Loader2 className="size-3.5 animate-spin" /> : <RefreshCw className="size-3.5" />}
                <span>立即同步</span>
              </button>
            </SettingRow>

            <div className="grid grid-cols-3 gap-2 pt-3">
              <div className="rounded-xl border border-border/65 bg-card/80 px-3 py-2">
                <div className="text-[10.5px] text-muted-foreground">Session Revision</div>
                <div className="mt-0.5 font-mono text-[13px] font-semibold text-foreground tabular-nums">
                  Rev #{liveRevision}
                </div>
              </div>
              <div className="rounded-xl border border-border/65 bg-card/80 px-3 py-2">
                <div className="text-[10.5px] text-muted-foreground">WS Event Seq</div>
                <div className="mt-0.5 font-mono text-[13px] font-semibold text-foreground tabular-nums">
                  #{wsLastSeq}
                </div>
              </div>
              <div className="rounded-xl border border-border/65 bg-card/80 px-3 py-2">
                <div className="text-[10.5px] text-muted-foreground">往返延迟 (RTT)</div>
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

          <SettingSection title="本地 IndexedDB 缓存">
            <SettingRow
              label={
                <span className="inline-flex items-center gap-1.5">
                  <Database className="size-3.5 text-muted-foreground" />
                  <span>本地快照存储</span>
                </span>
              }
              desc={`已缓存 ${model.sessions.length || workspaces.length} 个会话 · ${profiles.length} 个主机配置。清除后将返回登录页。`}
            >
              {confirmClear ? (
                <div className="flex items-center gap-1.5">
                  <button
                    type="button"
                    disabled={clearing}
                    onClick={() => void handleClearCache()}
                    className="h-8 rounded-lg bg-[var(--bad)] px-2.5 text-xs font-medium text-white cursor-pointer"
                  >
                    确认清除
                  </button>
                  <button
                    type="button"
                    onClick={() => setConfirmClear(false)}
                    className="h-8 rounded-lg border border-border bg-card px-2.5 text-xs text-foreground hover:bg-accent cursor-pointer"
                  >
                    取消
                  </button>
                </div>
              ) : (
                <button
                  type="button"
                  onClick={() => setConfirmClear(true)}
                  className="inline-flex h-8 items-center gap-1.5 rounded-lg border border-border bg-card px-3 text-xs text-muted-foreground transition-colors hover:border-[var(--bad)]/50 hover:bg-[var(--bad-bg)] hover:text-[var(--bad)] cursor-pointer"
                >
                  <Trash2 className="size-3.5" />
                  <span>清除本地缓存</span>
                </button>
              )}
            </SettingRow>
          </SettingSection>

          <SettingSection title="桌面 / 移动应用 (PWA)">
            <SettingRow
              label="安装为独立应用"
              desc={
                installPrompt
                  ? '将 Kore 安装到主屏幕或 Dock，获得无地址栏原生窗口体验。'
                  : '当前已作为应用运行，或浏览器暂未触发安装提示。'
              }
            >
              <button
                type="button"
                disabled={!installPrompt}
                onClick={onInstallPwa}
                className="inline-flex h-8 items-center gap-1.5 rounded-lg bg-primary px-3 text-xs font-medium text-primary-foreground transition-opacity hover:opacity-90 disabled:opacity-40 cursor-pointer"
              >
                <Download className="size-3.5" />
                <span>安装 PWA</span>
              </button>
            </SettingRow>
          </SettingSection>
        </>
      )}

      {tab === 'shortcuts' && (
        <SettingSection title="v2.1 全局快捷键" desc="在任意工作区和终端窗格中均可快速触发。">
          {SHORTCUTS.map((s) => (
            <div key={s.desc} className="flex items-center justify-between gap-3 py-2.5 first:pt-0 last:pb-0">
              <span className="text-[13px] text-foreground">{s.desc}</span>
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
