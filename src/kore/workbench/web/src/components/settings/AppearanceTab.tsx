import { useEffect, useMemo, useRef, useState } from 'react'
import { Monitor, Moon, Search, Sun, Trash2, Upload, X } from 'lucide-react'
import { toast } from 'sonner'
import { Segmented } from '@/components/Segmented'
import { SettingRow, SettingSection } from '@/components/settings/SettingRow'
import { BrandIcon } from '@/components/shell/ProgramIcon'
import { Button } from '@/components/ui/button'
import { Switch } from '@/components/ui/switch'
import { useIsMobile } from '@/hooks/useIsMobile'
import { formatChordForDisplay, keybindingsStore, useKeybindings } from '@/lib/keybindings'
import { paneStore, usePaneState } from '@/lib/pane/store'
import type { ChromeVisibility, DockPosition, LayoutDensity } from '@/lib/pane/types'
import {
  iconColorModeGet,
  iconColorModeSet,
  subscribeTermSettings,
  themeIdGet,
  themeIdSet,
  type IconColorMode,
} from '@/lib/term/settings'
import { broadcastTerminalSettings } from '@/lib/term/terminal'
import {
  deleteCustomTheme,
  listAllThemes,
  parseGhosttyTheme,
  parseItermColors,
  saveCustomTheme,
  type TerminalThemeMeta,
} from '@/lib/term/themes'
import { getTheme, setTheme, subscribeTheme, type Theme } from '@/lib/theme'
import { cn } from '@/lib/utils'

const SHELL_THEMES: Array<{ v: Theme; label: string; desc: string; icon: typeof Sun }> = [
  { v: 'light', label: '浅色', desc: '明亮通透', icon: Sun },
  { v: 'dark', label: '深色', desc: 'Soft Onyx', icon: Moon },
  { v: 'auto', label: '跟随系统', desc: '自动切换', icon: Monitor },
]

const ICON_PREVIEW_BRANDS = ['claude', 'codex', 'antigravity', 'tmux'] as const

type ThemeAppearanceFilter = 'all' | 'dark' | 'light'

function ThemeCards({ value, onChange }: { value: Theme; onChange: (v: Theme) => void }) {
  const onKeyDown = (e: React.KeyboardEvent<HTMLDivElement>) => {
    if (e.key !== 'ArrowLeft' && e.key !== 'ArrowRight') return
    e.preventDefault()
    const idx = SHELL_THEMES.findIndex((t) => t.v === value)
    const nextIdx =
      e.key === 'ArrowRight'
        ? (idx + 1) % SHELL_THEMES.length
        : (idx - 1 + SHELL_THEMES.length) % SHELL_THEMES.length
    onChange(SHELL_THEMES[nextIdx].v)
  }

  return (
    <div
      role="radiogroup"
      aria-label="壳体外观主题"
      onKeyDown={onKeyDown}
      className="grid grid-cols-3 gap-2.5"
    >
      {SHELL_THEMES.map(({ v, label, desc, icon: Icon }) => {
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
              <div className="min-w-0">
                <div className="truncate text-[13px] font-medium text-foreground">{label}</div>
                <div className="truncate text-[11px] text-muted-foreground">{desc}</div>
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

export function AppearanceTab() {
  const pane = usePaneState()
  const kb = useKeybindings()
  const mobile = useIsMobile()
  const fileInputRef = useRef<HTMLInputElement>(null)

  const [shellTheme, setShellThemeState] = useState<Theme>(getTheme)
  const [iconColorMode, setIconColorModeState] = useState<IconColorMode>(iconColorModeGet)
  const [termThemeId, setTermThemeIdState] = useState<string>(themeIdGet)
  const [termThemes, setTermThemes] = useState<TerminalThemeMeta[]>(listAllThemes)
  const [themeQuery, setThemeQuery] = useState('')
  const [appearanceFilter, setAppearanceFilter] = useState<ThemeAppearanceFilter>('all')

  useEffect(() => subscribeTheme(() => setShellThemeState(getTheme())), [])

  useEffect(
    () =>
      subscribeTermSettings(() => {
        setIconColorModeState(iconColorModeGet())
        setTermThemeIdState(themeIdGet())
        setTermThemes(listAllThemes())
      }),
    [],
  )

  void kb.version
  const cmdHint = (commandId: string) => {
    const binding = keybindingsStore.getBindingForCommand(commandId)
    return binding ? formatChordForDisplay(binding) : ''
  }
  const cycleDockKey = cmdHint('chrome.cycle_dock')
  const peekChromeKey = cmdHint('chrome.peek')
  const peekHeaderKey = cmdHint('chrome.peek_header')

  const pickShellTheme = (v: Theme) => {
    setTheme(v)
    setShellThemeState(v)
  }

  const pickIconColorMode = (v: IconColorMode) => {
    setIconColorModeState(iconColorModeSet(v))
  }

  const pickTermTheme = (id: string) => {
    const next = themeIdSet(id)
    setTermThemeIdState(next)
    broadcastTerminalSettings()
  }

  const handleImportThemeFile = async (file: File) => {
    const raw = await file.text()
    const isIterm = file.name.toLowerCase().endsWith('.itermcolors') || raw.includes('<plist')
    const baseName = file.name.replace(/\.(itermcolors|ghostty|conf|txt)$/i, '').trim()
    const parsed = isIterm
      ? parseItermColors(raw, baseName || undefined)
      : parseGhosttyTheme(raw, baseName || undefined)
    if (!parsed) {
      toast.error('无法解析主题文件', {
        description: '支持 Ghostty 配色文件（background/foreground/palette）或 iTerm2 .itermcolors XML',
      })
      return
    }
    const saved = saveCustomTheme(parsed)
    const nextId = themeIdSet(saved.id)
    broadcastTerminalSettings()
    setTermThemes(listAllThemes())
    setTermThemeIdState(nextId)
    toast.success('已导入并应用主题', { description: saved.name })
  }

  const handleDeleteCustomTheme = (t: TerminalThemeMeta) => {
    deleteCustomTheme(t.id)
    broadcastTerminalSettings()
    setTermThemes(listAllThemes())
    setTermThemeIdState(themeIdGet())
    toast('已删除自定义主题', { description: t.name })
  }

  const normalizedQuery = themeQuery.trim().toLowerCase()
  const showAutoTile =
    appearanceFilter === 'all' &&
    (!normalizedQuery ||
      'auto 跟随系统浅/深 跟随外观 light dark'.includes(normalizedQuery))

  const filteredThemes = useMemo(() => {
    return termThemes.filter((t) => {
      if (appearanceFilter !== 'all' && t.appearance !== appearanceFilter) return false
      if (!normalizedQuery) return true
      return `${t.name} ${t.id} ${t.appearance}`.toLowerCase().includes(normalizedQuery)
    })
  }, [termThemes, appearanceFilter, normalizedQuery])

  const programFillEnabled = pane.fillProgramColors !== 'off'

  return (
    <div className="flex flex-col gap-5">
      {/* Shell Theme */}
      <div className="flex flex-col gap-2.5">
        <div>
          <div className="text-[13.5px] font-medium text-foreground">壳体外观主题</div>
          <p className="mt-0.5 text-xs text-muted-foreground">
            深色模式遵循 Soft Onyx 契约：非焦点窗格始终保持 100% 全亮度，统一 1px 聚焦边框。
          </p>
        </div>
        <ThemeCards value={shellTheme} onChange={pickShellTheme} />
      </div>

      {/* Brand Icon Color Mode (Desktop & Mobile) */}
      <SettingSection title="图标与标识">
        <SettingRow
          label="品牌图标色彩"
          desc={
            <span className="inline-flex flex-wrap items-center gap-2">
              <span>控制侧栏、窗格顶栏与 Agent 列表中的官方品牌 Logo 配色风格。</span>
              <span className="inline-flex items-center gap-1.5 rounded-full border border-border/60 bg-background/70 px-2 py-0.5">
                {ICON_PREVIEW_BRANDS.map((brand) => (
                  <BrandIcon
                    key={brand}
                    name={brand}
                    size={12}
                    colored={iconColorMode === 'colored'}
                  />
                ))}
              </span>
            </span>
          }
        >
          <Segmented<IconColorMode>
            ariaLabel="品牌图标色彩"
            value={iconColorMode}
            onChange={pickIconColorMode}
            options={[
              { value: 'colored', label: '彩色官方图标' },
              { value: 'monochrome', label: '单色极简' },
            ]}
          />
        </SettingRow>
      </SettingSection>

      {/* Desktop-Only Chrome & Layout (hidden on mobile where it is a no-op) */}
      {!mobile && (
        <SettingSection title="工作台布局与窗格">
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

          <SettingRow
            label="窗格卡片密度"
            desc="Comfortable 采用 10px 圆角卡片，Compact 采用极简细分割线。"
          >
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
            label="自动均分窗格"
            desc="新增或关闭分屏时自动按窗格数均分剩余空间，同时保留手动拖拽比例。"
          >
            <Switch
              ariaLabel="自动均分窗格"
              checked={pane.autoBalance}
              onCheckedChange={(v) => paneStore.setAutoBalance(v)}
            />
          </SettingRow>

          <SettingRow
            label="程序背景色融合"
            desc="将 Neovim / TUI 报告的背景色无缝延展至窗格卡片内边距。"
          >
            <Switch
              ariaLabel="程序背景色融合"
              checked={programFillEnabled}
              onCheckedChange={(v) => paneStore.setFillProgramColors(v ? 'auto' : 'off')}
            />
          </SettingRow>

          {programFillEnabled && (
            <SettingRow
              label="同步染色窗格顶栏"
              desc="开启后窗格顶栏与终端程序背景融为一体。"
            >
              <Switch
                ariaLabel="同步染色窗格顶栏"
                checked={pane.fillIncludeHeader}
                onCheckedChange={(v) => paneStore.setFillIncludeHeader(v)}
              />
            </SettingRow>
          )}
        </SettingSection>
      )}

      {/* 41+ Terminal Color Themes Library */}
      <section className="flex flex-col gap-2.5">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div>
            <h3 className="text-[13.5px] font-medium text-foreground">
              终端配色主题库 ({termThemes.length})
            </h3>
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
              type="button"
              size="sm"
              variant="outline"
              className="h-7.5 gap-1.5 rounded-full text-xs"
              onClick={() => fileInputRef.current?.click()}
            >
              <Upload className="size-3" />
              <span>导入主题</span>
            </Button>
          </div>
        </div>

        <div className="flex flex-wrap items-center gap-2">
          <div className="flex h-8 min-w-[160px] flex-1 items-center gap-2 rounded-lg border border-border/70 bg-foreground/[0.03] px-2.5 focus-within:ring-2 focus-within:ring-ring">
            <Search className="size-3.5 shrink-0 text-muted-foreground" />
            <input
              value={themeQuery}
              onChange={(e) => setThemeQuery(e.target.value)}
              aria-label="筛选终端配色主题"
              placeholder="筛选主题名（如 merino、tokyo、catppuccin、light）…"
              className="min-w-0 flex-1 bg-transparent text-xs text-foreground placeholder:text-muted-foreground/70 focus-visible:outline-none"
            />
            {themeQuery && (
              <button
                type="button"
                aria-label="清空主题筛选"
                onClick={() => setThemeQuery('')}
                className="text-muted-foreground hover:text-foreground flex size-4.5 items-center justify-center rounded-full"
              >
                <X className="size-3" />
              </button>
            )}
          </div>
          <Segmented<ThemeAppearanceFilter>
            size="xs"
            ariaLabel="按明暗筛选主题"
            value={appearanceFilter}
            onChange={setAppearanceFilter}
            options={[
              { value: 'all', label: '全部' },
              { value: 'dark', label: '深色' },
              { value: 'light', label: '浅色' },
            ]}
          />
        </div>

        <div className="scrollbar-sleek grid max-h-[248px] grid-cols-2 gap-2 overflow-y-auto rounded-xl border border-border/55 bg-foreground/[0.015] p-2 sm:grid-cols-3 dark:border-white/[0.07]">
          {showAutoTile && (
            <button
              type="button"
              onClick={() => pickTermTheme('auto')}
              className={cn(
                'flex flex-col gap-1.5 rounded-[10px] border p-2 text-left transition-all focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring',
                termThemeId === 'auto'
                  ? 'border-foreground/45 bg-foreground/[0.07] ring-1 ring-foreground/20'
                  : 'border-border/60 bg-card/50 hover:border-foreground/25',
              )}
            >
              <div
                className="flex h-6 w-full items-center justify-between rounded-md border border-black/15 px-1.5"
                style={{
                  background: 'linear-gradient(135deg, #f6f4ef 48%, #070708 52%)',
                }}
              >
                <span className="font-mono text-[9.5px] font-bold text-[#1c1e1a]">A</span>
                <span className="flex items-center gap-0.5">
                  <span className="size-1.5 rounded-full bg-[#ff5370]" />
                  <span className="size-1.5 rounded-full bg-[#c3e88d]" />
                  <span className="size-1.5 rounded-full bg-[#ffcb6b]" />
                  <span className="size-1.5 rounded-full bg-[#82aaff]" />
                </span>
              </div>
              <div className="flex items-center justify-between gap-1">
                <span className="truncate text-[11.5px] font-medium text-foreground">
                  跟随系统浅/深
                </span>
              </div>
            </button>
          )}

          {filteredThemes.map((t) => {
            const active = termThemeId === t.id
            const p = t.palette
            const swatches = [p.red, p.green, p.yellow, p.blue]
            return (
              <div
                key={t.id}
                className={cn(
                  'group relative flex flex-col rounded-[10px] border transition-all',
                  active
                    ? 'border-foreground/45 bg-foreground/[0.07] ring-1 ring-foreground/20'
                    : 'border-border/60 bg-card/50 hover:border-foreground/25',
                )}
              >
                <button
                  type="button"
                  onClick={() => pickTermTheme(t.id)}
                  className="flex w-full flex-col gap-1.5 rounded-[9px] p-2 text-left focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
                >
                  <div
                    className="flex h-6 w-full items-center justify-between rounded-md border border-black/15 px-1.5 dark:border-white/10"
                    style={{ backgroundColor: p.background, color: p.foreground }}
                  >
                    <span className="font-mono text-[9.5px] font-semibold leading-none">
                      <span style={{ color: p.cursor }}>$</span>
                      <span className="ml-0.5 opacity-85">sh</span>
                    </span>
                    <span className="flex items-center gap-0.5" aria-hidden="true">
                      {swatches.map((hex, i) => (
                        <span
                          key={i}
                          className="size-1.5 rounded-full"
                          style={{ backgroundColor: hex }}
                        />
                      ))}
                    </span>
                  </div>
                  <div className="flex w-full items-center justify-between gap-1">
                    <span className="min-w-0 flex-1 truncate text-[11.5px] font-medium text-foreground">
                      {t.name}
                    </span>
                    {t.custom && <span className="w-5 shrink-0" />}
                  </div>
                </button>
                {t.custom && (
                  <button
                    type="button"
                    aria-label={`删除自定义主题 ${t.name}`}
                    title={`删除自定义主题 ${t.name}`}
                    onClick={() => handleDeleteCustomTheme(t)}
                    className="absolute right-1.5 bottom-1.5 flex size-5.5 items-center justify-center rounded-md text-muted-foreground transition-colors hover:bg-[var(--bad-bg)] hover:text-[var(--bad)] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
                  >
                    <Trash2 className="size-3" />
                  </button>
                )}
              </div>
            )
          })}

          {!showAutoTile && filteredThemes.length === 0 && (
            <div className="col-span-full py-6 text-center text-xs text-muted-foreground">
              未找到匹配的终端主题
            </div>
          )}
        </div>
      </section>
    </div>
  )
}
