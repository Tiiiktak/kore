import { useEffect, useState } from 'react'
import {
  Check,
  ChevronDown,
  ChevronRight,
  Loader2,
  Plus,
  RotateCcw,
  Trash2,
  X,
} from 'lucide-react'
import { toast } from 'sonner'
import { Segmented } from '@/components/Segmented'
import { SettingRow, SettingSection } from '@/components/settings/SettingRow'
import { BrandIcon } from '@/components/shell/ProgramIcon'
import { Button } from '@/components/ui/button'
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'
import { Input } from '@/components/ui/input'
import { Switch } from '@/components/ui/switch'
import {
  AGENT_PROFILE_PRESETS,
  DEFAULT_AGENT_PROFILES,
  DRIVER_LABELS,
  saveAgentProfiles,
  useAgentProfiles,
  type AgentProfile,
} from '@/lib/agents'
import type { AgentProvider, SessionRuntime, SessionView } from '@/lib/chat/events'
import {
  isTerminalOnlyProvider,
  resolveProviderCapabilities,
} from '@/lib/runtime/client-runtime'
import {
  autoTitleModeGet,
  autoTitleModeSet,
  iconColorModeGet,
  subscribeTermSettings,
  type AutoTitleMode,
  type IconColorMode,
} from '@/lib/term/settings'
import { cn } from '@/lib/utils'

type ModeKey = 'tmux-chat' | 'tmux-terminal' | 'structured' | 'native-pty'

function profileModeKey(p: AgentProfile): ModeKey {
  if (p.default_runtime === 'structured') return 'structured'
  if (p.default_runtime === 'native-pty') return 'native-pty'
  return p.default_view === 'chat' ? 'tmux-chat' : 'tmux-terminal'
}

function applyModeKey(k: ModeKey): { default_runtime: SessionRuntime; default_view: SessionView } {
  switch (k) {
    case 'structured':
      return { default_runtime: 'structured', default_view: 'chat' }
    case 'native-pty':
      return { default_runtime: 'native-pty', default_view: 'terminal' }
    case 'tmux-terminal':
      return { default_runtime: 'tmux', default_view: 'terminal' }
    default:
      return { default_runtime: 'tmux', default_view: 'chat' }
  }
}

const MODE_LABELS: Record<ModeKey, string> = {
  'tmux-chat': '终端 + 对话（可切换）',
  structured: '原生结构化对话',
  'tmux-terminal': 'tmux 终端',
  'native-pty': 'Native PTY 轻量终端',
}

const AUTO_TITLE_DESCRIPTIONS: Record<AutoTitleMode, string> = {
  auto: '优先显示用户自定义与智能摘要标题，自动回退至首句提示词或目录。',
  prompt: '直接提取会话第一条提问作为侧栏与窗格标题。',
  cwd: '始终按当前工作目录与前台进程命名，保持稳定可预测。',
  off: '保留原始会话名，不自动改写标题。',
}

function parseArgsText(raw: string): string[] {
  const out: string[] = []
  let cur = ''
  let quote: '"' | "'" | null = null
  for (let i = 0; i < raw.length; i++) {
    const ch = raw[i]
    if (quote) {
      if (ch === quote) quote = null
      else cur += ch
    } else if (ch === '"' || ch === "'") {
      quote = ch
    } else if (/\s/.test(ch)) {
      if (cur) {
        out.push(cur)
        cur = ''
      }
    } else {
      cur += ch
    }
  }
  if (cur) out.push(cur)
  return out
}

function formatArgsText(args: string[]): string {
  return args.map((a) => (/\s/.test(a) ? JSON.stringify(a) : a)).join(' ')
}

type ProfileDraft = {
  name: string
  binary: string
  argsText: string
  envRows: Array<{ k: string; v: string }>
}

function buildEnvFromRows(
  rows: Array<{ k: string; v: string }>,
): { ok: true; env: Record<string, string> } | { ok: false; invalidKey: string } {
  const nextEnv: Record<string, string> = {}
  for (const row of rows) {
    const k = row.k.trim()
    if (!k) continue
    if (!/^[A-Za-z_][A-Za-z0-9_]*$/.test(k)) {
      return { ok: false, invalidKey: k }
    }
    nextEnv[k] = row.v
  }
  return { ok: true, env: nextEnv }
}

function argsEqual(a: string[], b: string[]): boolean {
  if (a.length !== b.length) return false
  return a.every((v, i) => v === b[i])
}

function envEqual(a: Record<string, string>, b: Record<string, string>): boolean {
  const ak = Object.keys(a)
  const bk = Object.keys(b)
  if (ak.length !== bk.length) return false
  return ak.every((k) => Object.prototype.hasOwnProperty.call(b, k) && a[k] === b[k])
}

export function AgentProfilesSettings() {
  const profiles = useAgentProfiles()
  const [expandedId, setExpandedId] = useState<string | null>(null)
  const [saving, setSaving] = useState(false)
  const [drafts, setDrafts] = useState<Record<string, ProfileDraft>>({})
  const [autoTitleMode, setAutoTitleModeState] = useState<AutoTitleMode>(autoTitleModeGet)
  const [iconColorMode, setIconColorModeState] = useState<IconColorMode>(iconColorModeGet)

  useEffect(
    () =>
      subscribeTermSettings(() => {
        setAutoTitleModeState(autoTitleModeGet())
        setIconColorModeState(iconColorModeGet())
      }),
    [],
  )

  const openEditor = (p: AgentProfile) => {
    if (expandedId === p.id) {
      setExpandedId(null)
      return
    }
    setDrafts((prev) => ({
      ...prev,
      [p.id]: {
        name: p.name,
        binary: p.binary,
        argsText: formatArgsText(p.args),
        envRows: Object.entries(p.env || {}).map(([k, v]) => ({ k, v })),
      },
    }))
    setExpandedId(p.id)
  }

  const persist = async (next: AgentProfile[], msg?: string) => {
    setSaving(true)
    try {
      await saveAgentProfiles(next)
      if (msg) toast.success(msg)
    } catch (e) {
      toast.error('保存失败', { description: (e as Error).message })
    } finally {
      setSaving(false)
    }
  }

  const addPreset = async (presetIdx: number) => {
    const preset = AGENT_PROFILE_PRESETS[presetIdx]
    if (!preset) return
    const slugBase = preset.template.name
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, '-')
      .replace(/^-|-$/g, '') || preset.template.driver
    let id = slugBase
    let n = 2
    while (profiles.some((p) => p.id === id)) {
      id = `${slugBase}-${n++}`
    }
    const created: AgentProfile = { id, ...preset.template, env: { ...preset.template.env }, args: [...preset.template.args] }
    const next = [...profiles, created]
    await persist(next, `已添加 ${created.name}`)
    setDrafts((prev) => ({
      ...prev,
      [id]: {
        name: created.name,
        binary: created.binary,
        argsText: formatArgsText(created.args),
        envRows: Object.entries(created.env).map(([k, v]) => ({ k, v })),
      },
    }))
    setExpandedId(id)
  }

  const mergeDraftIntoProfile = (p: AgentProfile, draft?: ProfileDraft): AgentProfile => {
    if (!draft) return p
    const nextName = draft.name.trim() || p.name
    const nextBinary = draft.binary.trim()
    const nextArgs = parseArgsText(draft.argsText)
    const envRes = buildEnvFromRows(draft.envRows)
    return {
      ...p,
      name: nextName,
      binary: nextBinary,
      args: nextArgs,
      env: envRes.ok ? envRes.env : p.env,
    }
  }

  const updateProfileField = (id: string, patch: Partial<AgentProfile>) => {
    const next = profiles.map((p) =>
      p.id === id ? { ...mergeDraftIntoProfile(p, drafts[id]), ...patch } : p,
    )
    void persist(next)
  }

  const commitArgsDraft = (p: AgentProfile, argsText: string) => {
    const nextArgs = parseArgsText(argsText)
    if (!argsEqual(nextArgs, p.args)) {
      updateProfileField(p.id, { args: nextArgs })
    }
  }

  const commitEnvDraft = (p: AgentProfile, envRows: Array<{ k: string; v: string }>) => {
    const envRes = buildEnvFromRows(envRows)
    if (!envRes.ok) {
      toast.error(`环境变量名不合法: ${envRes.invalidKey}`)
      return
    }
    if (!envEqual(envRes.env, p.env || {})) {
      updateProfileField(p.id, { env: envRes.env })
    }
  }

  const saveExpandedProfile = async (p: AgentProfile) => {
    const d = drafts[p.id]
    if (!d) return
    const envRes = buildEnvFromRows(d.envRows)
    if (!envRes.ok) {
      toast.error(`环境变量名不合法: ${envRes.invalidKey}`)
      return
    }
    const nextName = d.name.trim() || p.name
    const nextBinary = d.binary.trim()
    const nextArgs = parseArgsText(d.argsText)
    const next = profiles.map((item) =>
      item.id === p.id
        ? { ...item, name: nextName, binary: nextBinary, args: nextArgs, env: envRes.env }
        : item,
    )
    setDrafts((prev) => ({
      ...prev,
      [p.id]: { ...d, name: nextName, binary: nextBinary },
    }))
    await persist(next, `已保存 ${nextName} 配置`)
  }

  const removeProfile = async (p: AgentProfile) => {
    const next = profiles.filter((x) => x.id !== p.id)
    if (next.length === 0) {
      toast.error('至少保留一个 Agent 配置')
      return
    }
    if (expandedId === p.id) setExpandedId(null)
    await persist(next, `已移除 ${p.name}`)
  }

  const resetDefaults = async () => {
    setExpandedId(null)
    await persist(DEFAULT_AGENT_PROFILES, '已恢复默认 Agent 配置')
  }

  return (
    <div className="flex flex-col gap-3.5">
      <div className="flex items-start justify-between gap-3">
        <div className="min-w-0">
          <div className="text-[13px] font-medium text-foreground">多 Agent 实例与连接配置</div>
          <p className="mt-0.5 text-xs leading-relaxed text-muted-foreground">
            可为 Claude / AGY / Codex / 通用 ACP 添加多个独立实例，自定义可执行路径、启动参数、环境变量与默认运行模式，同时保留 Kore 终端↔对话双向切换。
          </p>
        </div>

        <div className="flex shrink-0 items-center gap-1.5">
          <DropdownMenu>
            <DropdownMenuTrigger asChild>
              <Button size="sm" className="h-8 gap-1.5 text-xs" disabled={saving}>
                <Plus className="size-3.5" />
                <span>添加 Agent</span>
              </Button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end" className="w-64">
              <DropdownMenuLabel className="text-[11px] font-normal text-muted-foreground">
                选择预设模板
              </DropdownMenuLabel>
              <DropdownMenuSeparator />
              {AGENT_PROFILE_PRESETS.map((preset, idx) => (
                <DropdownMenuItem
                  key={preset.label}
                  onSelect={() => void addPreset(idx)}
                  className="flex items-start gap-2 py-2"
                >
                  <BrandIcon
                    name={preset.template.driver}
                    size="sm"
                    colored={iconColorMode === 'colored'}
                    className="mt-0.5"
                  />
                  <div className="min-w-0 flex-1">
                    <div className="text-xs font-medium text-foreground">{preset.label}</div>
                    <div className="text-[11px] text-muted-foreground">{preset.desc}</div>
                  </div>
                </DropdownMenuItem>
              ))}
            </DropdownMenuContent>
          </DropdownMenu>
        </div>
      </div>

      {/* Configured Agent instance list */}
      <div className="flex flex-col gap-2">
        {profiles.map((p) => {
          const isOpen = expandedId === p.id
          const envCount = Object.keys(p.env || {}).length
          const d = drafts[p.id] || {
            name: p.name,
            binary: p.binary,
            argsText: formatArgsText(p.args),
            envRows: Object.entries(p.env || {}).map(([k, v]) => ({ k, v })),
          }
          const modeKey = profileModeKey(p)

          return (
            <div
              key={p.id}
              data-agent-profile-card={p.id}
              className={cn(
                'overflow-hidden rounded-xl border transition-colors',
                isOpen
                  ? 'border-foreground/25 bg-card/90'
                  : 'border-border/70 bg-card/45 hover:border-border',
              )}
            >
              {/* Summary Row */}
              <div className="flex items-center gap-2.5 px-3 py-2.5">
                <button
                  type="button"
                  onClick={() => openEditor(p)}
                  className="flex min-w-0 flex-1 items-center gap-2.5 text-left"
                >
                  <span className="text-muted-foreground shrink-0">
                    {isOpen ? <ChevronDown className="size-3.5" /> : <ChevronRight className="size-3.5" />}
                  </span>
                  <span className="bg-foreground/[0.06] text-foreground/85 flex size-7 shrink-0 items-center justify-center rounded-lg">
                    <BrandIcon
                      name={p.driver}
                      size="sm"
                      colored={iconColorMode === 'colored'}
                    />
                  </span>
                  <div className="min-w-0 flex-1">
                    <div className="flex items-center gap-1.5">
                      <span className="truncate text-[13px] font-medium text-foreground">
                        {p.name}
                      </span>
                      <span className="rounded bg-foreground/[0.06] px-1.5 py-0.5 font-mono text-[10px] text-muted-foreground">
                        {p.driver}
                      </span>
                      {!p.enabled && (
                        <span className="rounded bg-muted px-1.5 py-0.5 text-[10px] text-muted-foreground">
                          已停用
                        </span>
                      )}
                    </div>
                    <div className="mt-0.5 flex min-w-0 flex-wrap items-center gap-x-2 gap-y-0.5 font-mono text-[11px] text-muted-foreground/75">
                      <span className="max-w-full break-all">
                        {p.binary || (isTerminalOnlyProvider(p.driver) ? '$SHELL' : p.driver)}
                      </span>
                      <span>·</span>
                      <span className="break-words">{MODE_LABELS[modeKey]}</span>
                      {envCount > 0 && (
                        <>
                          <span>·</span>
                          <span>{envCount} 环境变量</span>
                        </>
                      )}
                    </div>
                  </div>
                </button>

                {/* Quick enable toggle */}
                <Switch
                  size="sm"
                  ariaLabel={`启用 ${p.name}`}
                  checked={p.enabled}
                  onCheckedChange={(v) => updateProfileField(p.id, { enabled: v })}
                />
              </div>

              {/* Expanded Editor */}
              {isOpen && (
                <div className="flex min-w-0 flex-col gap-3 border-t border-border/55 bg-background/40 px-3.5 py-3">
                  <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
                    <label className="flex min-w-0 flex-col gap-1">
                      <span className="text-[11px] font-medium text-muted-foreground">显示名称</span>
                      <Input
                        value={d.name}
                        onChange={(e) =>
                          setDrafts((prev) => ({
                            ...prev,
                            [p.id]: { ...d, name: e.target.value },
                          }))
                        }
                        onBlur={() => {
                          const clean = d.name.trim() || p.name
                          if (clean !== d.name) {
                            setDrafts((prev) => ({
                              ...prev,
                              [p.id]: { ...d, name: clean },
                            }))
                          }
                          if (clean !== p.name) {
                            updateProfileField(p.id, { name: clean })
                          }
                        }}
                        placeholder="例如 OpenCode (ACP) 或 Claude (自定义)"
                        className="h-8 text-xs"
                      />
                    </label>

                    <label className="flex min-w-0 flex-col gap-1">
                      <span className="text-[11px] font-medium text-muted-foreground">
                        协议驱动（决定对话解析与原生连接）
                      </span>
                      <select
                        value={p.driver}
                        onChange={(e) => {
                          const drv = e.target.value as AgentProvider
                          const caps = resolveProviderCapabilities(drv)
                          const nextMode: ModeKey = isTerminalOnlyProvider(drv)
                            ? 'native-pty'
                            : caps.default_runtime === 'structured'
                              ? 'structured'
                              : modeKey === 'native-pty'
                                ? 'tmux-chat'
                                : modeKey
                          updateProfileField(p.id, {
                            driver: drv,
                            ...applyModeKey(nextMode),
                          })
                        }}
                        className="border-border/75 dark:border-white/[0.1] bg-foreground/[0.03] dark:bg-white/[0.035] text-foreground h-8 w-full min-w-0 rounded-[11px] border px-2.5 text-xs outline-none"
                      >
                        {(['claude', 'agy', 'codex', 'acp', 'shell'] as const).map((drv) => (
                          <option key={drv} value={drv}>
                            {DRIVER_LABELS[drv]} ({drv})
                          </option>
                        ))}
                      </select>
                    </label>

                    <label className="flex min-w-0 flex-col gap-1">
                      <span className="text-[11px] font-medium text-muted-foreground">
                        可执行文件路径 / 命令（Binary）
                      </span>
                      <Input
                        value={d.binary}
                        onChange={(e) =>
                          setDrafts((prev) => ({
                            ...prev,
                            [p.id]: { ...d, binary: e.target.value },
                          }))
                        }
                        onBlur={() => {
                          const clean = d.binary.trim()
                          if (clean !== d.binary) {
                            setDrafts((prev) => ({
                              ...prev,
                              [p.id]: { ...d, binary: clean },
                            }))
                          }
                          if (clean !== p.binary) {
                            updateProfileField(p.id, { binary: clean })
                          }
                        }}
                        placeholder={
                          p.driver === 'acp'
                            ? 'opencode / kiro / 或自定义 ACP CLI 路径'
                            : p.driver === 'codex'
                              ? 'codex 或自定义 Codex CLI 路径'
                              : p.driver === 'agy'
                                ? 'agy 或 /abs/path/to/agy'
                                : p.driver === 'claude'
                                  ? 'claude 或 /abs/path/to/claude'
                                  : '/bin/bash（留空使用默认 Shell）'
                        }
                        className="h-8 font-mono text-xs"
                      />
                    </label>

                    <label className="flex min-w-0 flex-col gap-1">
                      <span className="text-[11px] font-medium text-muted-foreground">默认运行模式</span>
                      <select
                        value={modeKey}
                        onChange={(e) =>
                          updateProfileField(p.id, applyModeKey(e.target.value as ModeKey))
                        }
                        className="border-border/75 dark:border-white/[0.1] bg-foreground/[0.03] dark:bg-white/[0.035] text-foreground h-8 w-full min-w-0 rounded-[11px] border px-2.5 text-xs outline-none"
                      >
                        {resolveProviderCapabilities(p.driver).supports_structured && (
                          <>
                            <option value="tmux-chat">终端 + 对话（tmux，可双向切换）</option>
                            <option value="structured">原生结构化对话（ACP / Stream / App-Server）</option>
                          </>
                        )}
                        <option value="tmux-terminal">tmux 终端</option>
                        <option value="native-pty">Native PTY 轻量终端（无 tmux）</option>
                      </select>
                    </label>
                  </div>

                  {/* Extra CLI args */}
                  <label className="flex flex-col gap-1">
                    <span className="text-[11px] font-medium text-muted-foreground">
                      {p.driver === 'acp'
                        ? 'ACP 启动参数（空格分隔，如 acp 或 --stdio，将原样传递给进程）'
                        : '附加启动参数（空格分隔，如 --model gpt-5.4）'}
                    </span>
                    <Input
                      value={d.argsText}
                      onChange={(e) =>
                        setDrafts((prev) => ({
                          ...prev,
                          [p.id]: { ...d, argsText: e.target.value },
                        }))
                      }
                      onBlur={() => commitArgsDraft(p, d.argsText)}
                      placeholder={p.driver === 'acp' ? 'acp' : '可选 CLI 参数'}
                      className="h-8 font-mono text-xs"
                    />
                  </label>

                  {/* Custom Environment Variables */}
                  <div className="flex flex-col gap-1.5">
                    <div className="flex items-center justify-between">
                      <span className="text-[11px] font-medium text-muted-foreground">
                        自定义环境变量（如 CODEX_HOME、CLAUDE_CONFIG_DIR、http_proxy）
                      </span>
                      <button
                        type="button"
                        onClick={() =>
                          setDrafts((prev) => ({
                            ...prev,
                            [p.id]: { ...d, envRows: [...d.envRows, { k: '', v: '' }] },
                          }))
                        }
                        className="text-muted-foreground hover:text-foreground inline-flex items-center gap-1 text-[11px] font-medium"
                      >
                        <Plus className="size-3" /> 添加变量
                      </button>
                    </div>
                    {d.envRows.length === 0 ? (
                      <div className="rounded-lg border border-dashed border-border/60 px-2.5 py-1.5 text-[11px] text-muted-foreground/75">
                        暂无自定义环境变量（继承节点默认环境）
                      </div>
                    ) : (
                      <div className="flex flex-col gap-1.5">
                        {d.envRows.map((row, rIdx) => (
                          <div key={rIdx} className="flex min-w-0 items-center gap-1.5">
                            <Input
                              value={row.k}
                              onChange={(e) => {
                                const nextRows = d.envRows.map((x, i) =>
                                  i === rIdx ? { ...x, k: e.target.value } : x,
                                )
                                setDrafts((prev) => ({ ...prev, [p.id]: { ...d, envRows: nextRows } }))
                              }}
                              onBlur={() => commitEnvDraft(p, d.envRows)}
                              placeholder="KEY"
                              className="h-7.5 w-32 shrink-0 font-mono text-[11.5px] sm:w-36"
                            />
                            <span className="text-muted-foreground font-mono text-xs">=</span>
                            <Input
                              value={row.v}
                              onChange={(e) => {
                                const nextRows = d.envRows.map((x, i) =>
                                  i === rIdx ? { ...x, v: e.target.value } : x,
                                )
                                setDrafts((prev) => ({ ...prev, [p.id]: { ...d, envRows: nextRows } }))
                              }}
                              onBlur={() => commitEnvDraft(p, d.envRows)}
                              placeholder="VALUE"
                              className="h-7.5 min-w-0 flex-1 font-mono text-[11.5px]"
                            />
                            <button
                              type="button"
                              aria-label="删除环境变量"
                              onClick={() => {
                                const nextRows = d.envRows.filter((_, i) => i !== rIdx)
                                setDrafts((prev) => ({ ...prev, [p.id]: { ...d, envRows: nextRows } }))
                                commitEnvDraft(p, nextRows)
                              }}
                              className="text-muted-foreground hover:text-destructive flex size-7 shrink-0 items-center justify-center rounded-md"
                            >
                              <X className="size-3.5" />
                            </button>
                          </div>
                        ))}
                      </div>
                    )}
                  </div>

                  {/* Footer actions for this profile */}
                  <div className="flex items-center justify-between border-t border-border/50 pt-2">
                    {!p.builtin ? (
                      <Button
                        type="button"
                        variant="ghost"
                        size="sm"
                        onClick={() => void removeProfile(p)}
                        className="h-7 gap-1 text-xs text-destructive hover:bg-destructive/10 hover:text-destructive"
                      >
                        <Trash2 className="size-3.5" />
                        <span>删除实例</span>
                      </Button>
                    ) : (
                      <span className="text-[11px] text-muted-foreground/65">内置默认实例（可自定义路径与环境变量）</span>
                    )}
                    <Button
                      type="button"
                      size="sm"
                      disabled={saving}
                      onClick={() => void saveExpandedProfile(p)}
                      className="h-7 gap-1 text-xs"
                    >
                      {saving ? (
                        <Loader2 className="size-3 animate-spin" />
                      ) : (
                        <Check className="size-3" />
                      )}
                      <span>保存参数与环境变量</span>
                    </Button>
                  </div>
                </div>
              )}
            </div>
          )
        })}
      </div>

      <div className="flex justify-end pt-1">
        <button
          type="button"
          onClick={() => void resetDefaults()}
          disabled={saving}
          className="text-muted-foreground hover:text-foreground inline-flex items-center gap-1 text-[11.5px] transition-colors"
        >
          <RotateCcw className="size-3" />
          <span>恢复默认配置</span>
        </button>
      </div>

      {/* Auto Session Title Strategy */}
      <SettingSection title="自动会话标题策略" className="pt-1">
        <SettingRow
          label="会话标题来源"
          desc={AUTO_TITLE_DESCRIPTIONS[autoTitleMode]}
        >
          <Segmented<AutoTitleMode>
            size="xs"
            ariaLabel="自动会话标题策略"
            value={autoTitleMode}
            onChange={(v) => setAutoTitleModeState(autoTitleModeSet(v))}
            options={[
              { value: 'auto', label: '智能标题' },
              { value: 'prompt', label: '首句提示词' },
              { value: 'cwd', label: '目录 · 进程' },
              { value: 'off', label: '关闭' },
            ]}
          />
        </SettingRow>
      </SettingSection>
    </div>
  )
}
