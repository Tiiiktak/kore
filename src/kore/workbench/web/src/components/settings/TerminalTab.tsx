import { useEffect, useMemo, useState, useSyncExternalStore } from 'react'
import { ChevronRight, RotateCcw } from 'lucide-react'
import { toast } from 'sonner'
import { Segmented } from '@/components/Segmented'
import { SettingRow, SettingSection } from '@/components/settings/SettingRow'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Switch } from '@/components/ui/switch'
import { activityStore, useActivityStore } from '@/lib/activity'
import { kAudioGet, kAudioSet } from '@/lib/api'
import { formatChordForDisplay, keybindingsStore, useKeybindings } from '@/lib/keybindings'
import { buildNodes, emptyLabels, nodeName, nodeOrder } from '@/lib/kore'
import { useRosterCtx } from '@/lib/roster-context'
import {
  getMobileDisplayModeSnapshot,
  getMobileKeyboardPrefsSnapshot,
  saveMobileDisplayMode,
  saveMobileKeyboardPrefs,
  subscribeMobilePrefs,
  type MobileDisplayMode,
} from '@/lib/term/mobile-display'
import {
  copySheenGet,
  copySheenSet,
  cursorBlinkGet,
  cursorBlinkSet,
  cursorRoundedGet,
  cursorRoundedSet,
  cursorShaderGet,
  cursorShaderSet,
  cursorStyleGet,
  cursorStyleSet,
  cursorThicknessGet,
  cursorThicknessSet,
  defaultCwdGet,
  defaultCwdSet,
  defaultNodeIpGet,
  defaultNodeIpSet,
  fontFamilyGet,
  fontFamilySet,
  fontGet,
  fontSet,
  forceThemePaletteGet,
  forceThemePaletteSet,
  isWebglFallbackActive,
  lineHeightGet,
  lineHeightSet,
  minContrastGet,
  minContrastSet,
  mouseModeGet,
  mouseModeSet,
  osc52ReadPolicyGet,
  osc52ReadPolicySet,
  osc52ResetAll,
  osc52WritePolicyGet,
  osc52WritePolicySet,
  predictiveEchoGet,
  predictiveEchoSet,
  rendererGet,
  rendererSet,
  scrollbackGet,
  scrollbackSet,
  subscribeTermSettings,
  undoableForSecsGet,
  undoableForSecsSet,
  type CursorShaderMode,
  type CursorStyle,
  type MouseMode,
  type Osc52ReadPolicy,
  type Osc52WritePolicy,
  type Renderer,
} from '@/lib/term/settings'
import { broadcastTerminalSettings } from '@/lib/term/terminal'
import { cn } from '@/lib/utils'

const RENDERERS: Array<{ value: Renderer; label: string }> = [
  { value: 'auto', label: '自动' },
  { value: 'dom', label: 'DOM' },
  { value: 'webgl', label: 'WebGL' },
]

const CURSOR_SHADERS: Array<{ v: CursorShaderMode; label: string }> = [
  { v: 'off', label: '关闭' },
  { v: 'warp', label: 'Warp' },
  { v: 'sweep', label: 'Sweep' },
  { v: 'comet', label: 'Comet' },
  { v: 'blaze', label: 'Blaze' },
  { v: 'gradient', label: 'Gradient' },
]

const FONT_PRESETS: Array<{ value: string; label: string }> = [
  { value: '', label: '系统默认（JetBrains Mono）' },
  { value: '"JetBrains Mono", ui-monospace, monospace', label: 'JetBrains Mono' },
  { value: '"Fira Code", ui-monospace, monospace', label: 'Fira Code' },
  { value: '"Cascadia Code", ui-monospace, monospace', label: 'Cascadia Code' },
  { value: '"SF Mono", Menlo, ui-monospace, monospace', label: 'SF Mono / Menlo' },
  { value: '"Maple Mono", ui-monospace, monospace', label: 'Maple Mono' },
  { value: '"MesloLGS NF", ui-monospace, monospace', label: 'MesloLGS NF' },
]

const SCROLLBACK_PRESETS = [2000, 10000, 25000, 50000] as const

const MOBILE_DISPLAY_DESC: Record<MobileDisplayMode, string> = {
  pan: '保持桌面真实列宽，左右滑屏查看，绝不挤压桌面终端布局。',
  zoom: '等比缩放至手机屏宽，无损镜像桌面会话，双指可自由放大。',
  fit: '按手机屏宽重排终端列数（软键盘弹起时普通屏幕冻结行高）。',
}

export function TerminalTab({ open = true }: { open?: boolean }) {
  const { roster } = useRosterCtx()
  const act = useActivityStore()
  const kb = useKeybindings()

  // Bidirectionally synced mobile prefs via useSyncExternalStore
  const mobileDisplayMode = useSyncExternalStore(
    subscribeMobilePrefs,
    getMobileDisplayModeSnapshot,
    getMobileDisplayModeSnapshot,
  )
  const mobileKbPrefs = useSyncExternalStore(
    subscribeMobilePrefs,
    getMobileKeyboardPrefsSnapshot,
    getMobileKeyboardPrefsSnapshot,
  )

  // New session defaults
  const [defaultNodeIp, setDefaultNodeIpState] = useState(defaultNodeIpGet)
  const [defaultCwd, setDefaultCwdState] = useState(defaultCwdGet)

  // Typography & scrollback
  const [fontSize, setFontSizeState] = useState(fontGet)
  const [fontFamily, setFontFamilyState] = useState(fontFamilyGet)
  const [customFontMode, setCustomFontMode] = useState(
    () => !FONT_PRESETS.some((p) => p.value === fontFamilyGet()),
  )
  const [lineHeight, setLineHeightState] = useState(lineHeightGet)
  const [scrollback, setScrollbackState] = useState(scrollbackGet)

  // Rendering & color
  const [renderer, setRendererState] = useState<Renderer>(rendererGet)
  const [webglFallback, setWebglFallback] = useState(isWebglFallbackActive)
  const [mouseMode, setMouseModeState] = useState<MouseMode>(mouseModeGet)
  const [forcePalette, setForcePaletteState] = useState(forceThemePaletteGet)
  const [minContrast, setMinContrastState] = useState(minContrastGet)

  // Cursor appearance
  const [cursorStyle, setCursorStyleState] = useState<CursorStyle>(cursorStyleGet)
  const [cursorBlink, setCursorBlinkState] = useState(cursorBlinkGet)
  const [cursorShader, setCursorShaderState] = useState<CursorShaderMode>(cursorShaderGet)
  const [cursorThickness, setCursorThicknessState] = useState(cursorThicknessGet)
  const [cursorRounded, setCursorRoundedState] = useState(cursorRoundedGet)

  // Security & close protection
  const [osc52WritePolicy, setOsc52WritePolicyState] = useState<Osc52WritePolicy>(osc52WritePolicyGet)
  const [osc52ReadPolicy, setOsc52ReadPolicyState] = useState<Osc52ReadPolicy>(osc52ReadPolicyGet)
  const [copySheen, setCopySheenState] = useState(copySheenGet)
  const [predictiveEcho, setPredictiveEchoState] = useState(predictiveEchoGet)
  const [undoSecs, setUndoSecsState] = useState(undoableForSecsGet)

  // Experimental remote audio
  const [remoteAudioOn, setRemoteAudioOn] = useState(false)
  const [expOpen, setExpOpen] = useState(false)

  useEffect(() => {
    const sync = () => {
      setDefaultNodeIpState(defaultNodeIpGet())
      setDefaultCwdState(defaultCwdGet())
      setFontSizeState(fontGet())
      setFontFamilyState(fontFamilyGet())
      setLineHeightState(lineHeightGet())
      setScrollbackState(scrollbackGet())
      setRendererState(rendererGet())
      setWebglFallback(isWebglFallbackActive())
      setMouseModeState(mouseModeGet())
      setForcePaletteState(forceThemePaletteGet())
      setMinContrastState(minContrastGet())
      setCursorStyleState(cursorStyleGet())
      setCursorBlinkState(cursorBlinkGet())
      setCursorShaderState(cursorShaderGet())
      setCursorThicknessState(cursorThicknessGet())
      setCursorRoundedState(cursorRoundedGet())
      setOsc52WritePolicyState(osc52WritePolicyGet())
      setOsc52ReadPolicyState(osc52ReadPolicyGet())
      setCopySheenState(copySheenGet())
      setPredictiveEchoState(predictiveEchoGet())
      setUndoSecsState(undoableForSecsGet())
    }
    return subscribeTermSettings(sync)
  }, [])

  useEffect(() => {
    if (!open) return
    let alive = true
    void kAudioGet()
      .then((res) => {
        if (alive) setRemoteAudioOn(Boolean(res?.enabled))
      })
      .catch(() => {})
    return () => {
      alive = false
    }
  }, [open])

  const labels = roster?.labels || emptyLabels
  const nodeOptions = useMemo(() => {
    const nodes = buildNodes(roster?.nodes || [])
    const ips = Object.keys(nodes).sort((a, b) =>
      nodeOrder(a, nodes) < nodeOrder(b, nodes) ? -1 : 1,
    )
    return ips.map((ip) => ({
      ip,
      label: `${nodeName(ip, nodes, labels)}${nodes[ip]?.self ? '（本机）' : ''}`,
    }))
  }, [roster, labels])

  void kb.version
  const undoCloseBinding = keybindingsStore.getBindingForCommand('pane.undo_close')
  const undoCloseKey = undoCloseBinding ? formatChordForDisplay(undoCloseBinding) : ''

  const bumpFont = (delta: number) => {
    const next = fontSet(fontSize + delta)
    setFontSizeState(next)
    broadcastTerminalSettings()
  }

  const selectFontPreset = (val: string) => {
    if (val === '__custom__') {
      setCustomFontMode(true)
      return
    }
    setCustomFontMode(false)
    setFontFamilyState(fontFamilySet(val))
    broadcastTerminalSettings()
  }

  const selectedFontPresetValue = customFontMode
    ? '__custom__'
    : FONT_PRESETS.some((p) => p.value === fontFamily)
      ? fontFamily
      : '__custom__'

  return (
    <div className="flex flex-col gap-4">
      {/* 1. New Session Defaults */}
      <SettingSection title="新建默认">
        <SettingRow
          label="默认机器"
          desc="新建终端或工作区时默认选中的目标节点。"
        >
          <select
            aria-label="新建终端默认机器"
            value={defaultNodeIp}
            onChange={(e) => setDefaultNodeIpState(defaultNodeIpSet(e.target.value))}
            className="h-8 max-w-[220px] rounded-lg border border-border/75 bg-background px-2.5 text-xs text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
          >
            <option value="">本机（自动）</option>
            {nodeOptions.map((n) => (
              <option key={n.ip} value={n.ip}>
                {n.label}
              </option>
            ))}
          </select>
        </SettingRow>

        <SettingRow
          label="默认工作目录"
          desc="新建终端未指定目录时的初始路径（留空默认 ~）。"
        >
          <div className="flex items-center gap-1.5">
            <Input
              aria-label="新建终端默认工作目录"
              value={defaultCwd}
              onChange={(e) => setDefaultCwdState(e.target.value)}
              onBlur={() => setDefaultCwdState(defaultCwdSet(defaultCwd))}
              onKeyDown={(e) => {
                if (e.key === 'Enter') {
                  setDefaultCwdState(defaultCwdSet(defaultCwd))
                  ;(e.target as HTMLInputElement).blur()
                }
              }}
              placeholder="~"
              spellCheck={false}
              className="h-8 w-44 font-mono text-xs sm:w-52"
            />
            {defaultCwd !== '~' && (
              <button
                type="button"
                aria-label="重置默认工作目录为 ~"
                title="重置为 ~"
                onClick={() => setDefaultCwdState(defaultCwdSet('~'))}
                className="text-muted-foreground hover:text-foreground flex size-7.5 items-center justify-center rounded-lg hover:bg-foreground/[0.06] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
              >
                <RotateCcw className="size-3.5" />
              </button>
            )}
          </div>
        </SettingRow>
      </SettingSection>

      {/* 2. Font & Buffer */}
      <SettingSection title="字体与缓冲">
        <SettingRow
          label="终端字号"
          desc="范围 8–24px，立即同步所有打开的终端面板（含移动端）。"
        >
          <div className="flex items-center gap-1.5">
            <Button
              type="button"
              variant="outline"
              size="icon"
              className="size-7.5 rounded-full"
              disabled={fontSize <= 8}
              onClick={() => bumpFont(-1)}
              aria-label="字号减小"
            >
              −
            </Button>
            <span className="w-11 text-center font-mono text-xs tabular-nums">{fontSize}px</span>
            <Button
              type="button"
              variant="outline"
              size="icon"
              className="size-7.5 rounded-full"
              disabled={fontSize >= 24}
              onClick={() => bumpFont(1)}
              aria-label="字号增大"
            >
              +
            </Button>
          </div>
        </SettingRow>

        <SettingRow
          label="等宽字体族"
          desc="选择常用编程等宽字体，或输入本机已安装的字体名称。"
        >
          <div className="flex flex-col items-stretch gap-1.5 sm:items-end">
            <select
              aria-label="终端字体族预设"
              value={selectedFontPresetValue}
              onChange={(e) => selectFontPreset(e.target.value)}
              className="h-8 w-52 rounded-lg border border-border/75 bg-background px-2.5 text-xs text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
            >
              {FONT_PRESETS.map((p) => (
                <option key={p.label} value={p.value}>
                  {p.label}
                </option>
              ))}
              <option value="__custom__">自定义字体栈…</option>
            </select>
            {selectedFontPresetValue === '__custom__' && (
              <Input
                aria-label="自定义终端字体族"
                value={fontFamily}
                onChange={(e) => setFontFamilyState(e.target.value)}
                onBlur={() => {
                  setFontFamilyState(fontFamilySet(fontFamily))
                  broadcastTerminalSettings()
                }}
                onKeyDown={(e) => {
                  if (e.key === 'Enter') {
                    setFontFamilyState(fontFamilySet(fontFamily))
                    broadcastTerminalSettings()
                  }
                }}
                placeholder='"Berkeley Mono", monospace'
                spellCheck={false}
                className="h-7.5 w-52 font-mono text-[11.5px]"
              />
            )}
          </div>
        </SettingRow>

        <SettingRow
          label="行高 (Line Height)"
          desc="调节终端文本行距（1.0–1.8，默认 1.2）。"
        >
          <div className="flex items-center gap-2">
            <input
              type="range"
              aria-label="终端行高"
              min={10}
              max={18}
              step={1}
              value={Math.round(lineHeight * 10)}
              onChange={(e) => {
                setLineHeightState(lineHeightSet(Number(e.target.value) / 10))
                broadcastTerminalSettings()
              }}
              className="w-24 accent-[var(--claude)] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
            />
            <span className="w-9 text-right font-mono text-xs tabular-nums">
              {lineHeight.toFixed(1)}
            </span>
          </div>
        </SettingRow>

        <SettingRow
          label="回滚缓冲行数 (Scrollback)"
          desc="单终端保留的历史输出行数（1,000–50,000，过高会增加内存占用）。"
        >
          <div className="flex flex-col items-start gap-1.5 sm:items-end">
            <div className="flex items-center gap-2">
              <input
                type="range"
                aria-label="终端回滚缓冲行数"
                min={1000}
                max={50000}
                step={1000}
                value={scrollback}
                onChange={(e) => {
                  setScrollbackState(scrollbackSet(Number(e.target.value)))
                  broadcastTerminalSettings()
                }}
                className="w-24 accent-[var(--claude)] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
              />
              <span className="w-16 text-right font-mono text-xs tabular-nums">
                {scrollback.toLocaleString()}
              </span>
            </div>
            <div className="flex items-center gap-1">
              {SCROLLBACK_PRESETS.map((n) => (
                <button
                  key={n}
                  type="button"
                  onClick={() => {
                    setScrollbackState(scrollbackSet(n))
                    broadcastTerminalSettings()
                  }}
                  className={cn(
                    'rounded-full px-2 py-0.5 font-mono text-[10px] transition-colors',
                    scrollback === n
                      ? 'bg-foreground text-background font-medium'
                      : 'bg-foreground/[0.06] text-muted-foreground hover:text-foreground',
                  )}
                >
                  {n / 1000}k
                </button>
              ))}
            </div>
          </div>
        </SettingRow>
      </SettingSection>

      {/* 3. Rendering & Color */}
      <SettingSection title="渲染与色彩">
        <SettingRow
          label="终端渲染器"
          badge={
            webglFallback ? (
              <span className="rounded-full bg-[var(--warn)]/15 px-2 py-0.5 text-[10.5px] font-medium text-[var(--warn)]">
                WebGL 异常 · 已降级 DOM
              </span>
            ) : renderer !== 'dom' ? (
              <span className="rounded-full bg-[var(--ok)]/12 px-2 py-0.5 text-[10.5px] font-medium text-[var(--ok)]">
                GPU 可用
              </span>
            ) : null
          }
          desc="「自动」在支持 WebGL2 的屏幕（含 HiDPI/Retina）启用 GPU 加速，上下文丢失时自动降级 DOM。"
        >
          <Segmented<Renderer>
            ariaLabel="终端渲染器"
            value={renderer}
            onChange={(v) => {
              setRendererState(rendererSet(v))
              setWebglFallback(isWebglFallbackActive())
              broadcastTerminalSettings()
            }}
            options={RENDERERS}
          />
        </SettingRow>

        <SettingRow
          label="终端鼠标模式"
          desc="「原生透传」支持按住 Shift 临时框选复制；「文本选择」默认直接拖选复制。"
        >
          <Segmented<MouseMode>
            ariaLabel="终端鼠标模式"
            value={mouseMode}
            onChange={(v) => {
              setMouseModeState(mouseModeSet(v))
              broadcastTerminalSettings()
            }}
            options={[
              { value: 'native', label: '原生透传' },
              { value: 'select', label: '文本选择' },
            ]}
          />
        </SettingRow>

        <SettingRow
          label="Force Theme Palette"
          desc="将 TUI 输出的 256 色 / 真彩色重映射至当前所选主题色板。"
        >
          <Switch
            ariaLabel="Force Theme Palette"
            checked={forcePalette}
            onCheckedChange={(v) => {
              setForcePaletteState(forceThemePaletteSet(v))
              broadcastTerminalSettings()
            }}
          />
        </SettingRow>

        <SettingRow
          label="最小文本对比度保护"
          desc="自动提亮或加深低对比度前景色（1.0 = 关闭，推荐 4.5 WCAG AA）。"
        >
          <div className="flex items-center gap-2">
            <input
              type="range"
              aria-label="最小文本对比度保护"
              min={10}
              max={70}
              step={5}
              value={Math.round(Math.min(7, minContrast) * 10)}
              onChange={(e) => {
                setMinContrastState(minContrastSet(Number(e.target.value) / 10))
                broadcastTerminalSettings()
              }}
              className="w-24 accent-[var(--claude)] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
            />
            <span className="w-9 text-right font-mono text-xs tabular-nums">
              {minContrast <= 1 ? '关闭' : minContrast.toFixed(1)}
            </span>
          </div>
        </SettingRow>
      </SettingSection>

      {/* 4. Cursor Appearance */}
      <SettingSection title="光标外观">
        <SettingRow label="光标样式" desc="选择终端主光标形状。">
          <Segmented<CursorStyle>
            ariaLabel="光标样式"
            value={cursorStyle}
            onChange={(v) => {
              setCursorStyleState(cursorStyleSet(v))
              broadcastTerminalSettings()
            }}
            options={[
              { value: 'block', label: '方块' },
              { value: 'bar', label: '竖线' },
              { value: 'underline', label: '下划线' },
            ]}
          />
        </SettingRow>

        <SettingRow label="光标闪烁" desc="静止时以标准节拍闪烁终端光标。">
          <Switch
            ariaLabel="光标闪烁"
            checked={cursorBlink}
            onCheckedChange={(v) => {
              setCursorBlinkState(cursorBlinkSet(v))
              broadcastTerminalSettings()
            }}
          />
        </SettingRow>

        <SettingRow label="光标拖尾着色器" desc="开启丝滑光标格间滑行与拖尾视觉效果。">
          <select
            aria-label="光标拖尾着色器"
            value={cursorShader}
            onChange={(e) => {
              setCursorShaderState(cursorShaderSet(e.target.value as CursorShaderMode))
              broadcastTerminalSettings()
            }}
            className="h-8 rounded-lg border border-border/75 bg-background px-2.5 text-xs text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
          >
            {CURSOR_SHADERS.map((s) => (
              <option key={s.v} value={s.v}>
                {s.label}
              </option>
            ))}
          </select>
        </SettingRow>

        <SettingRow label="光标粗细 (0.5–3.0px)" desc="自定义竖线、下划线与描边厚度。">
          <div className="flex items-center gap-2">
            <input
              type="range"
              aria-label="光标粗细"
              min={5}
              max={30}
              step={5}
              value={Math.round(cursorThickness * 10)}
              onChange={(e) => {
                setCursorThicknessState(cursorThicknessSet(Number(e.target.value) / 10))
                broadcastTerminalSettings()
              }}
              className="w-24 accent-[var(--claude)] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
            />
            <span className="w-10 text-right font-mono text-xs tabular-nums">
              {cursorThickness.toFixed(1)}px
            </span>
          </div>
        </SettingRow>

        <SettingRow label="圆角光标" desc="为终端光标渲染柔和圆角边缘。">
          <Switch
            ariaLabel="圆角光标"
            checked={cursorRounded}
            onCheckedChange={(v) => {
              setCursorRoundedState(cursorRoundedSet(v))
              broadcastTerminalSettings()
            }}
          />
        </SettingRow>
      </SettingSection>

      {/* 5. Mobile & Touch (bidirectionally synced via useSyncExternalStore) */}
      <SettingSection
        title="移动端与触控"
        desc="与移动端终端底部工具栏双向实时同步。"
      >
        <SettingRow
          label="移动端显示模式"
          desc={MOBILE_DISPLAY_DESC[mobileDisplayMode]}
        >
          <Segmented<MobileDisplayMode>
            ariaLabel="移动端显示模式"
            value={mobileDisplayMode}
            onChange={(v) => {
              saveMobileDisplayMode(v)
              broadcastTerminalSettings()
            }}
            options={[
              { value: 'pan', label: '桌面同步' },
              { value: 'zoom', label: '适配缩放' },
              { value: 'fit', label: '重排手机' },
            ]}
          />
        </SettingRow>

        <SettingRow
          label="手动弹出键盘"
          desc="触控浏览终端时不自动弹起系统软键盘，点击直连键盘按钮后才输入。"
        >
          <Switch
            ariaLabel="手动弹出键盘"
            checked={mobileKbPrefs.openKeyboardManually}
            onCheckedChange={(v) => saveMobileKeyboardPrefs({ openKeyboardManually: v })}
          />
        </SettingRow>

        <SettingRow
          label="输入法自动纠错"
          desc="开启移动端浏览器拼写纠错与首字母大写（写命令时建议关闭）。"
        >
          <Switch
            ariaLabel="输入法自动纠错"
            checked={mobileKbPrefs.autocorrect}
            onCheckedChange={(v) => saveMobileKeyboardPrefs({ autocorrect: v })}
          />
        </SettingRow>

        <SettingRow
          label="发送后保持键盘展开"
          desc="在移动端发送命令或快捷键后不主动收起软键盘。"
        >
          <Switch
            ariaLabel="发送后保持键盘展开"
            checked={mobileKbPrefs.keepKeyboardOpen}
            onCheckedChange={(v) => saveMobileKeyboardPrefs({ keepKeyboardOpen: v })}
          />
        </SettingRow>
      </SettingSection>

      {/* 6. Security & Close Protection */}
      <SettingSection title="安全与关闭保护">
        <SettingRow
          label="OSC 52 剪贴板权限"
          desc="独立控制远端程序写入与读取本地剪贴板的权限，支持一键恢复安全默认值。"
        >
          <div className="flex flex-wrap items-center justify-start gap-1.5 sm:justify-end">
            <select
              aria-label="OSC 52 写入权限"
              value={osc52WritePolicy}
              onChange={(e) => {
                setOsc52WritePolicyState(
                  osc52WritePolicySet(e.target.value as Osc52WritePolicy),
                )
                broadcastTerminalSettings()
              }}
              className="h-7.5 rounded-lg border border-border/75 bg-background px-2 text-[11px] text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
            >
              <option value="ask">写入：每次询问</option>
              <option value="allow">写入：始终允许</option>
              <option value="deny">写入：拒绝</option>
            </select>
            <select
              aria-label="OSC 52 读取权限"
              value={osc52ReadPolicy}
              onChange={(e) => {
                setOsc52ReadPolicyState(osc52ReadPolicySet(e.target.value as Osc52ReadPolicy))
                broadcastTerminalSettings()
              }}
              className="h-7.5 rounded-lg border border-border/75 bg-background px-2 text-[11px] text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
            >
              <option value="deny">读取：默认拒绝</option>
              <option value="ask">读取：每次询问</option>
            </select>
            <Button
              type="button"
              size="sm"
              variant="outline"
              className="h-7.5 rounded-full px-2.5 text-[11px]"
              onClick={() => {
                osc52ResetAll()
                broadcastTerminalSettings()
                setOsc52WritePolicyState(osc52WritePolicyGet())
                setOsc52ReadPolicyState(osc52ReadPolicyGet())
                toast.success('已重置 OSC 52 剪贴板权限策略')
              }}
            >
              重置
            </Button>
          </div>
        </SettingRow>

        <SettingRow
          label="复制微光动效"
          desc="复制终端选区时触发一次高光扫过反馈。"
        >
          <Switch
            ariaLabel="复制微光动效"
            checked={copySheen}
            onCheckedChange={(v) => {
              setCopySheenState(copySheenSet(v))
              broadcastTerminalSettings()
            }}
          />
        </SettingRow>

        <SettingRow
          label="规范行预测本地回显"
          desc="高延迟链路上仅在普通 Shell 行编辑时本地预测回显（进入 Vim / TUI 自动关闭）。"
        >
          <Switch
            ariaLabel="规范行预测本地回显"
            checked={predictiveEcho}
            onCheckedChange={(v) => {
              setPredictiveEchoState(predictiveEchoSet(v))
              broadcastTerminalSettings()
            }}
          />
        </SettingRow>

        <SettingRow
          label="关闭后悔期 (0–300s)"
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
              onChange={(e) => setUndoSecsState(undoableForSecsSet(Number(e.target.value)))}
              className="w-24 accent-[var(--claude)] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
            />
            <span className="w-10 text-right font-mono text-xs tabular-nums">
              {undoSecs === 0 ? '关闭' : `${undoSecs}s`}
            </span>
          </div>
        </SettingRow>

        <SettingRow
          label="关闭忙碌进程前确认"
          desc="关闭包含运行中、阻塞或未读会话的窗格时弹出进程清单并支持点击直跳。"
        >
          <Switch
            ariaLabel="关闭忙碌进程前确认"
            checked={act.matrix.askBeforeClosingBusy}
            onCheckedChange={(v) => activityStore.updateMatrix({ askBeforeClosingBusy: v })}
          />
        </SettingRow>
      </SettingSection>

      {/* Collapsible Experimental: Remote Audio PCM */}
      <div className="rounded-2xl border border-border/55 bg-foreground/[0.015] dark:border-white/[0.07] dark:bg-white/[0.02]">
        <button
          type="button"
          aria-expanded={expOpen}
          onClick={() => setExpOpen((v) => !v)}
          className="flex w-full items-center justify-between px-3.5 py-2.5 text-xs font-medium text-muted-foreground transition-colors hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring rounded-2xl"
        >
          <span className="flex items-center gap-2">
            <span>实验性：远端语音块 (AUDIO_PCM)</span>
            {remoteAudioOn && (
              <span className="rounded-full bg-[var(--claude)]/15 px-1.5 py-0.5 text-[10px] font-medium text-[var(--claude)]">
                已开启
              </span>
            )}
          </span>
          <ChevronRight
            className={cn('size-3.5 transition-transform duration-150', expOpen && 'rotate-90')}
          />
        </button>
        {expOpen && (
          <div className="border-t border-border/50 px-3.5 py-3 dark:border-white/[0.06]">
            <SettingRow
              label="启用 16kHz PCM 远端语音通道"
              desc={
                <>
                  开启{' '}
                  <code className="rounded bg-muted px-1 py-0.5 font-mono text-[11px] text-foreground">
                    /api/kore/audio
                  </code>{' '}
                  通道，用于移动端 Push-to-Talk 语音编程。
                </>
              }
            >
              <Switch
                ariaLabel="实验性远端语音块"
                checked={remoteAudioOn}
                onCheckedChange={(v) => {
                  setRemoteAudioOn(v)
                  void kAudioSet(v).catch(() => {
                    setRemoteAudioOn(!v)
                    toast.error('当前服务端暂不支持远端音频通道')
                  })
                }}
              />
            </SettingRow>
          </div>
        )}
      </div>
    </div>
  )
}
