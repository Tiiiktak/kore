import { useEffect, useMemo, useState } from 'react'
import { Import, Plus, Server, Terminal, X } from 'lucide-react'
import { toast } from 'sonner'
import { Button } from '@/components/ui/button'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogTitle,
} from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import { CopyLine } from '@/components/CopyLine'
import { DirPicker } from '@/components/DirPicker'
import { Segmented } from '@/components/Segmented'
import { useSessionCreate } from '@/hooks/useSessionCreate'
import { useAgentProfiles, type AgentProfile } from '@/lib/agents'
import { apiGet, kPost } from '@/lib/api'
import type { RuntimeMode } from '@/lib/contracts.generated'
import { buildNodes, emptyLabels, nodeName, nodeOrder, type NodeView } from '@/lib/kore'
import type { AgentProvider, SessionRuntime, SessionView } from '@/lib/chat/events'
import {
  isTerminalOnlyProvider,
  useProviderCapabilities,
} from '@/lib/runtime/client-runtime'
import type { Labels, Roster } from '@/lib/types'
import { setUi, useUi, type LaunchTab, type NewSessionPrefill } from '@/lib/ui'
import { cn } from '@/lib/utils'

interface ChatCapabilities {
  ok: boolean
  agy_acp?: { available?: boolean; version?: string; error?: string }
  claude_stream?: { available?: boolean }
  codex_cli?: { available?: boolean }
  native_pty?: { available?: boolean }
}

interface Unmanaged {
  name: string
  cwd?: string
  windows?: number
  attached?: boolean
  adoptable?: boolean
  why?: string
}

interface JoinInfo {
  ok: boolean
  server: string
  install: string
  command: string
  enabled: boolean
  clients: Array<{ node_ip: string; hostname: string; online: boolean; last_seen_s: number; sessions: number }>
}

type LaunchMode = 'tmux-terminal' | 'tmux-chat' | 'structured' | 'native-pty'

function profileToLaunchMode(p: AgentProfile): LaunchMode {
  if (p.default_runtime === 'structured') return 'structured'
  if (p.default_runtime === 'native-pty') return 'native-pty'
  return p.default_view === 'chat' ? 'tmux-chat' : 'tmux-terminal'
}

function modeToRuntimeView(mode: LaunchMode): { runtime: SessionRuntime; view: SessionView } {
  switch (mode) {
    case 'tmux-chat':
      return { runtime: 'tmux', view: 'chat' }
    case 'structured':
      return { runtime: 'structured', view: 'chat' }
    case 'native-pty':
      return { runtime: 'native-pty', view: 'terminal' }
    default:
      return { runtime: 'tmux', view: 'terminal' }
  }
}

const RUNTIME_MODE_OPTIONS: Array<{ value: RuntimeMode; label: string }> = [
  { value: 'approval-required', label: '需审批' },
  { value: 'auto-accept-edits', label: '自动编辑' },
  { value: 'auto', label: '自动' },
  { value: 'full-access', label: '完全访问' },
]

const LAUNCH_TABS: Array<{ id: LaunchTab; label: string; icon: typeof Plus }> = [
  { id: 'new', label: '新建会话', icon: Plus },
  { id: 'adopt', label: '接管会话', icon: Import },
  { id: 'machine', label: '添加机器', icon: Server },
]

/**
 * Unified Creation & Connection Hub:
 * Consolidates 新建会话 + 接管已有会话 + 添加机器 into one Soft Onyx modal
 * with instant segmented-pill tab switching and shared machine selection.
 */
export function LaunchDialog({
  roster,
  onAdopted,
}: {
  roster: Roster | null
  onAdopted: () => void
}) {
  const { launchOpen: open, launchTab: tab, launchPrefill: prefill } = useUi()
  const prefix = roster?.prefix || 'kore-'
  const labels = roster?.labels || emptyLabels
  const nodes = useMemo(() => buildNodes(roster?.nodes || []), [roster])
  const ips = useMemo(
    () => Object.keys(nodes).sort((a, b) => (nodeOrder(a, nodes) < nodeOrder(b, nodes) ? -1 : 1)),
    [nodes],
  )

  const close = () => setUi({ launchOpen: false, launchPrefill: null })
  const switchTab = (next: LaunchTab) => setUi({ launchTab: next })

  return (
    <Dialog
      open={open}
      onOpenChange={(v) => setUi(v ? { launchOpen: true } : { launchOpen: false, launchPrefill: null })}
    >
      <DialogContent showCloseButton={false} className="gap-4 sm:max-w-[512px]">
        <DialogTitle className="sr-only">
          {LAUNCH_TABS.find((t) => t.id === tab)?.label || '新建会话'}
        </DialogTitle>
        <DialogDescription className="sr-only">
          新建 Agent 或终端会话、接管已有 tmux 会话、或将新机器接入 Kore 看板
        </DialogDescription>

        {/* Unified Soft Onyx segmented tab header */}
        <div className="flex items-center justify-between gap-2">
          <div
            role="tablist"
            aria-label="新建与接入"
            className="inline-flex items-center gap-0.5 rounded-full bg-foreground/[0.055] p-[3px] ring-1 ring-foreground/[0.06] dark:bg-white/[0.06] dark:ring-white/[0.08]"
          >
            {LAUNCH_TABS.map(({ id, label, icon: Icon }) => {
              const active = tab === id
              return (
                <button
                  key={id}
                  type="button"
                  role="tab"
                  aria-selected={active}
                  onClick={() => switchTab(id)}
                  className={cn(
                    'inline-flex h-7.5 items-center gap-1.5 rounded-full px-3 text-[12.5px] transition-all duration-150 select-none',
                    active
                      ? 'bg-background font-medium text-foreground shadow-[0_1px_3px_rgba(0,0,0,0.14)] dark:bg-white/[0.14] dark:text-zinc-50 dark:shadow-[0_1px_4px_rgba(0,0,0,0.4)]'
                      : 'text-muted-foreground hover:text-foreground',
                  )}
                >
                  <Icon className="size-3.5 shrink-0 opacity-85" />
                  <span>{label}</span>
                </button>
              )
            })}
          </div>

          <button
            type="button"
            onClick={close}
            aria-label="关闭"
            className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground flex size-7.5 shrink-0 items-center justify-center rounded-full transition-colors"
          >
            <X className="size-4" />
          </button>
        </div>

        {/* Active tab panel */}
        {tab === 'new' && (
          <NewSessionTab
            open={open}
            prefix={prefix}
            labels={labels}
            nodes={nodes}
            ips={ips}
            prefill={prefill}
            onClose={close}
            onGoAddMachine={() => switchTab('machine')}
          />
        )}
        {tab === 'adopt' && (
          <AdoptSessionTab
            open={open}
            prefix={prefix}
            labels={labels}
            nodes={nodes}
            ips={ips}
            onAdopted={onAdopted}
            onGoAddMachine={() => switchTab('machine')}
          />
        )}
        {tab === 'machine' && <AddMachineTab open={open} />}
      </DialogContent>
    </Dialog>
  )
}

function MachinePills({
  ips,
  node,
  nodes,
  labels,
  onSelect,
  onAddMachine,
}: {
  ips: string[]
  node: string
  nodes: Record<string, NodeView>
  labels: Labels
  onSelect: (ip: string) => void
  onAddMachine: () => void
}) {
  return (
    <div className="scrollbar-sleek flex max-h-24 min-w-0 flex-wrap items-center gap-1.5 overflow-y-auto">
      {ips.map((ip) => {
        const selected = ip === node
        const info = nodes[ip]
        const label = nodeName(ip, nodes, labels)
        return (
          <button
            key={ip}
            type="button"
            onClick={() => onSelect(ip)}
            className={cn(
              'inline-flex max-w-full min-w-0 items-center gap-1.5 rounded-full border px-3 py-1 text-xs transition-all',
              selected
                ? 'border-transparent bg-foreground font-medium text-background shadow-xs'
                : 'border-border/65 bg-foreground/[0.03] text-muted-foreground hover:border-foreground/20 hover:bg-foreground/[0.06] hover:text-foreground dark:border-white/[0.08] dark:bg-white/[0.035]',
            )}
            title={`${label} (${ip})`}
          >
            <Server className="size-3 shrink-0 opacity-70" />
            <span className="min-w-0 truncate">{label}</span>
            {info?.self && label !== '本机' && (
              <span
                className={cn(
                  'shrink-0 rounded-full px-1.5 text-[10px]',
                  selected ? 'bg-background/20 text-background' : 'bg-foreground/[0.06] text-muted-foreground',
                )}
              >
                本机
              </span>
            )}
          </button>
        )
      })}
      <button
        type="button"
        onClick={onAddMachine}
        className="inline-flex items-center gap-1 rounded-full border border-dashed border-border/75 px-2.5 py-1 text-xs text-muted-foreground transition-colors hover:border-foreground/30 hover:bg-foreground/[0.04] hover:text-foreground"
      >
        <Plus className="size-3" />
        <span>添加机器</span>
      </button>
    </div>
  )
}

function NewSessionTab({
  open,
  prefix,
  labels,
  nodes,
  ips,
  prefill,
  onClose,
  onGoAddMachine,
}: {
  open: boolean
  prefix: string
  labels: Labels
  nodes: Record<string, NodeView>
  ips: string[]
  prefill: NewSessionPrefill | null
  onClose: () => void
  onGoAddMachine: () => void
}) {
  const allProfiles = useAgentProfiles()
  const enabledProfiles = useMemo(() => {
    const list = allProfiles.filter((p) => p.enabled)
    return list.length > 0 ? list : allProfiles
  }, [allProfiles])

  const [node, setNode] = useState('')
  const [name, setName] = useState('')
  const [cwd, setCwd] = useState('~')
  const [role, setRole] = useState('')
  const [model, setModel] = useState('')
  const [runtimeMode, setRuntimeMode] = useState<RuntimeMode | ''>('')
  const [profileId, setProfileId] = useState<string>('claude')
  const [mode, setMode] = useState<LaunchMode>('tmux-chat')
  const [capsState, setCapsState] = useState<{ node: string; data: ChatCapabilities } | null>(null)
  const [busy, setBusy] = useState(false)
  const create = useSessionCreate()

  const activeProfile = useMemo(
    () => enabledProfiles.find((p) => p.id === profileId) || enabledProfiles[0],
    [enabledProfiles, profileId],
  )
  const provider: AgentProvider = activeProfile?.driver || 'claude'
  const providerCaps = useProviderCapabilities(provider)

  useEffect(() => {
    if (!open) return
    const nextProv = (prefill?.provider || 'claude') as AgentProvider
    const matched =
      enabledProfiles.find((p) => p.id === nextProv) ||
      enabledProfiles.find((p) => p.driver === nextProv) ||
      enabledProfiles[0]
    setNode(prefill?.node_ip || '')
    setName('')
    setCwd(prefill?.cwd || '~')
    setRole('')
    setModel('')
    setRuntimeMode('')
    setProfileId(matched?.id || 'claude')
    setMode(
      matched
        ? profileToLaunchMode(matched)
        : isTerminalOnlyProvider(nextProv)
          ? 'native-pty'
          : 'tmux-chat',
    )
    setCapsState(null)
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, prefill])

  useEffect(() => {
    if (open && !node && ips.length) setNode(ips.find((i) => nodes[i]?.self) || ips[0])
  }, [open, node, ips, nodes])

  useEffect(() => {
    if (!open || !node) return
    let alive = true
    apiGet<ChatCapabilities>('/api/kore/chat/capabilities?node_ip=' + encodeURIComponent(node))
      .then((d) => {
        if (alive && d?.ok) setCapsState({ node, data: d })
      })
      .catch(() => {
        if (alive) setCapsState(null)
      })
    return () => {
      alive = false
    }
  }, [open, node])

  const caps = capsState?.node === node ? capsState.data : null
  const structuredAllowed = providerCaps.supports_structured
  const tmuxChatAllowed = providerCaps.supports_structured || providerCaps.default_view === 'chat'
  const supportedRuntimeModes = providerCaps.supported_runtime_modes || []

  const effectiveMode: LaunchMode = useMemo(() => {
    if (mode === 'structured' && !structuredAllowed) {
      return tmuxChatAllowed ? 'tmux-chat' : 'native-pty'
    }
    if (mode === 'tmux-chat' && !tmuxChatAllowed) {
      return 'native-pty'
    }
    return mode
  }, [mode, structuredAllowed, tmuxChatAllowed])

  const handleProfileChange = (nextId: string) => {
    setProfileId(nextId)
    setModel('')
    setRuntimeMode('')
    const p = enabledProfiles.find((x) => x.id === nextId)
    if (p) setMode(profileToLaunchMode(p))
  }

  const acpBadge =
    providerCaps.supports_acp && caps?.agy_acp?.available && provider === 'agy'
      ? caps.agy_acp.version
        ? `ACP ${caps.agy_acp.version}`
        : 'ACP 就绪'
      : providerCaps.supports_acp
        ? 'ACP 协议'
        : provider === 'codex' && caps?.codex_cli?.available
          ? 'App-Server 就绪'
          : null

  const modeHint =
    effectiveMode === 'structured'
      ? '直接启动原生结构化对话，无需终端。'
      : effectiveMode === 'tmux-chat'
        ? '在 tmux 中运行 Agent，默认以对话视图打开，可随时切回终端。'
        : effectiveMode === 'native-pty'
          ? '通过独立 Native PTY 直接启动无 tmux 轻量终端（升级不断连）。'
          : '在选定机器创建 tmux 会话并预填启动命令（不自动回车）。'

  const submit = async () => {
    if (!name.trim() || !node || busy) return
    const { runtime, view } = modeToRuntimeView(effectiveMode)
    setBusy(true)
    const ok = await create.run(node, name, cwd, role, {
      provider,
      runtime,
      view,
      profile_id: activeProfile?.id || undefined,
      binary: activeProfile?.binary || undefined,
      extra_args: activeProfile?.args?.length ? activeProfile.args : undefined,
      env: activeProfile?.env && Object.keys(activeProfile.env).length > 0 ? activeProfile.env : undefined,
      model: model.trim() || undefined,
      runtime_mode: runtimeMode || undefined,
    })
    setBusy(false)
    if (ok) onClose()
  }

  return (
    <div className="flex min-w-0 flex-col gap-3.5">
      <p className="-mt-1 text-xs leading-relaxed break-words text-muted-foreground">{modeHint}</p>

      <Field label="机器">
        <MachinePills
          ips={ips}
          node={node}
          nodes={nodes}
          labels={labels}
          onSelect={setNode}
          onAddMachine={onGoAddMachine}
        />
      </Field>

      <Field label="名称">
        <div className="border-border/75 dark:border-white/[0.1] bg-foreground/[0.03] dark:bg-white/[0.035] focus-within:border-foreground/30 focus-within:bg-background dark:focus-within:bg-white/[0.05] focus-within:ring-foreground/[0.08] flex h-9 items-center rounded-[11px] border px-3 transition-all focus-within:ring-3">
          <span className="shrink-0 font-mono text-xs text-muted-foreground select-none">
            {prefix}
          </span>
          <input
            value={name}
            onChange={(e) => setName(e.target.value)}
            placeholder="worker1"
            autoFocus
            onKeyDown={(e) => e.key === 'Enter' && void submit()}
            className="h-full min-w-0 flex-1 bg-transparent pl-0.5 text-sm text-foreground placeholder:text-muted-foreground/75 outline-none"
          />
        </div>
      </Field>

      <Field
        label="Agent"
        extra={
          activeProfile &&
          (activeProfile.binary || Object.keys(activeProfile.env || {}).length > 0) ? (
            <span
              className="min-w-0 flex-1 truncate text-right font-mono text-[10.5px] text-muted-foreground"
              title={`${activeProfile.binary || activeProfile.driver}${Object.keys(activeProfile.env || {}).length ? ` · ${Object.keys(activeProfile.env).length} env` : ''}`}
            >
              {activeProfile.binary || activeProfile.driver}
              {Object.keys(activeProfile.env || {}).length > 0
                ? ` · ${Object.keys(activeProfile.env).length} env`
                : ''}
            </span>
          ) : null
        }
      >
        <div className="flex flex-wrap gap-1.5" role="radiogroup" aria-label="选择 Agent">
          {enabledProfiles.map((p) => {
            const selected = p.id === activeProfile?.id
            return (
              <button
                key={p.id}
                type="button"
                role="radio"
                aria-checked={selected}
                onClick={() => handleProfileChange(p.id)}
                className={cn(
                  'inline-flex max-w-full min-w-0 items-center gap-1.5 rounded-full border px-3 py-1 text-xs transition-all',
                  selected
                    ? 'border-transparent bg-foreground font-medium text-background shadow-xs'
                    : 'border-border/65 bg-foreground/[0.03] text-muted-foreground hover:border-foreground/20 hover:bg-foreground/[0.06] hover:text-foreground dark:border-white/[0.08] dark:bg-white/[0.035]',
                )}
                title={`${p.name} (${p.driver}${p.binary ? ` · ${p.binary}` : ''})`}
              >
                <span className="min-w-0 truncate">{p.name}</span>
                {p.name.toLowerCase() !== p.driver && (
                  <span
                    className={cn(
                      'shrink-0 rounded-full px-1.5 font-mono text-[10px]',
                      selected
                        ? 'bg-background/20 text-background'
                        : 'bg-foreground/[0.06] text-muted-foreground',
                    )}
                  >
                    {p.driver}
                  </span>
                )}
              </button>
            )
          })}
        </div>
      </Field>

      <Field
        label="模式"
        extra={
          acpBadge ? (
            <span className="rounded-full bg-foreground/[0.06] px-2 py-0.5 font-mono text-[10px] text-muted-foreground">
              {acpBadge}
            </span>
          ) : null
        }
      >
        <Segmented
          ariaLabel="选择模式"
          value={effectiveMode}
          onChange={setMode}
          className="self-start flex-wrap"
          options={[
            { value: 'tmux-terminal', label: '终端', title: 'tmux 后端 · 终端视图' },
            {
              value: 'tmux-chat',
              label: '终端 + 对话',
              disabled: !tmuxChatAllowed,
              title: tmuxChatAllowed ? 'tmux 后端 · 默认对话视图' : '当前类型仅支持终端模式',
            },
            {
              value: 'structured',
              label: '原生对话',
              disabled: !structuredAllowed,
              title: structuredAllowed
                ? `无终端原生结构化对话（${providerCaps.label}）`
                : '当前类型不支持原生结构化对话',
            },
            { value: 'native-pty', label: 'Native PTY', title: 'Native PTY 后端 · 终端视图' },
          ]}
        />
      </Field>

      {(providerCaps.supports_permissions && supportedRuntimeModes.length > 0) ||
      providerCaps.supports_model_switch ? (
        <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
          {providerCaps.supports_permissions && supportedRuntimeModes.length > 0 && (
            <Field label="权限模式（可选）">
              <select
                value={runtimeMode}
                onChange={(e) => setRuntimeMode(e.target.value as RuntimeMode | '')}
                className="border-border/75 dark:border-white/[0.1] bg-foreground/[0.03] dark:bg-white/[0.035] text-foreground h-9 w-full min-w-0 rounded-[11px] border px-2.5 text-xs outline-none"
              >
                <option value="">默认</option>
                {RUNTIME_MODE_OPTIONS.filter((opt) =>
                  supportedRuntimeModes.includes(opt.value),
                ).map((opt) => (
                  <option key={opt.value} value={opt.value}>
                    {opt.label}
                  </option>
                ))}
              </select>
            </Field>
          )}
          {providerCaps.supports_model_switch && (
            <Field label="模型（可选）">
              <Input
                value={model}
                onChange={(e) => setModel(e.target.value)}
                list="kore-launch-models"
                placeholder={providerCaps.default_models[0] || '留空使用默认模型'}
                className="h-9 font-mono text-xs"
              />
              {providerCaps.default_models.length > 0 && (
                <datalist id="kore-launch-models">
                  {providerCaps.default_models.map((m) => (
                    <option key={m} value={m} />
                  ))}
                </datalist>
              )}
            </Field>
          )}
        </div>
      ) : null}

      <Field label="工作目录">
        <DirPicker nodeIp={node} value={cwd} onChange={setCwd} disabled={!node} />
      </Field>

      <Field label="备注（可选）">
        <Input
          value={role}
          onChange={(e) => setRole(e.target.value)}
          placeholder="用途或任务说明"
          onKeyDown={(e) => e.key === 'Enter' && void submit()}
        />
      </Field>

      <DialogFooter>
        <Button variant="ghost" onClick={onClose}>
          取消
        </Button>
        <Button onClick={() => void submit()} disabled={busy || !name.trim() || !node}>
          {busy ? '新建中…' : '新建'}
        </Button>
      </DialogFooter>
    </div>
  )
}

function AdoptSessionTab({
  open,
  prefix,
  labels,
  nodes,
  ips,
  onAdopted,
  onGoAddMachine,
}: {
  open: boolean
  prefix: string
  labels: Labels
  nodes: Record<string, NodeView>
  ips: string[]
  onAdopted: () => void
  onGoAddMachine: () => void
}) {
  const [node, setNode] = useState('')
  const [list, setList] = useState<Unmanaged[]>([])
  const [err, setErr] = useState('')
  const [loading, setLoading] = useState(false)
  const [busyName, setBusyName] = useState('')

  useEffect(() => {
    if (open) setNode('')
  }, [open])
  useEffect(() => {
    if (open && !node && ips.length) setNode(ips.find((i) => nodes[i]?.self) || ips[0])
  }, [open, node, ips, nodes])

  useEffect(() => {
    if (!open || !node) return
    let alive = true
    setLoading(true)
    setErr('')
    setList([])
    apiGet<{ ok: boolean; sessions: Unmanaged[]; error?: string }>(
      '/api/kore/unmanaged?node_ip=' + encodeURIComponent(node),
    )
      .then((d) => {
        if (!alive) return
        if (!d.ok) throw new Error(d.error || '读取失败')
        setList(d.sessions || [])
      })
      .catch((e) => alive && setErr((e as Error).message))
      .finally(() => alive && setLoading(false))
    return () => {
      alive = false
    }
  }, [open, node])

  const adopt = async (name: string) => {
    setBusyName(name)
    try {
      await kPost('adopt', { node_ip: node, name })
      toast('已接管', { description: `${name} → ${prefix}${name}` })
      setList((l) => l.filter((x) => x.name !== name))
      setTimeout(onAdopted, 1500)
    } catch (e) {
      toast.error('接管失败', { description: (e as Error).message })
    } finally {
      setBusyName('')
    }
  }

  return (
    <div className="flex min-w-0 flex-col gap-3.5">
      <p className="-mt-1 text-xs leading-relaxed break-words text-muted-foreground">
        将机器上未带 {prefix} 前缀的 tmux 会话纳入管理，仅重命名会话，不影响内部进程。
      </p>

      <Field label="机器">
        <MachinePills
          ips={ips}
          node={node}
          nodes={nodes}
          labels={labels}
          onSelect={setNode}
          onAddMachine={onGoAddMachine}
        />
      </Field>

      <div className="scrollbar-sleek flex max-h-[44vh] flex-col gap-1.5 overflow-y-auto">
        {loading && (
          <div className="rounded-xl border border-dashed border-border/60 py-8 text-center text-xs text-muted-foreground">
            正在扫描 tmux 会话…
          </div>
        )}
        {err && (
          <div className="rounded-xl border border-[var(--bad)]/25 bg-[var(--bad)]/[0.05] px-3.5 py-4 text-center text-xs break-words [overflow-wrap:anywhere] text-[var(--bad)]">
            {err}
          </div>
        )}
        {!loading && !err && list.length === 0 && (
          <div className="rounded-xl border border-dashed border-border/60 py-8 text-center text-xs text-muted-foreground">
            这台机器上没有未纳管的 tmux 会话
          </div>
        )}
        {list.map((u) => (
          <div
            key={u.name}
            className="flex min-w-0 items-center gap-3 overflow-hidden rounded-xl border border-border/55 bg-foreground/[0.02] px-3.5 py-2.5 transition-colors hover:bg-foreground/[0.045] dark:border-white/[0.07] dark:bg-white/[0.025]"
          >
            <div className="flex size-8 shrink-0 items-center justify-center rounded-lg bg-foreground/[0.05] text-muted-foreground dark:bg-white/[0.06]">
              <Terminal className="size-3.5" />
            </div>
            <div className="min-w-0 flex-1">
              <div className="truncate font-mono text-[13px] font-medium text-foreground">{u.name}</div>
              <div className="mt-0.5 truncate text-[11px] text-muted-foreground">
                {[u.windows ? `${u.windows} 窗口` : '', u.attached ? '已连接' : '', u.cwd]
                  .filter(Boolean)
                  .join(' · ')}
                {u.adoptable === false && u.why ? ` · ${u.why}` : ''}
              </div>
            </div>
            <Button
              size="sm"
              variant="outline"
              disabled={!!busyName || u.adoptable === false}
              title={u.adoptable === false ? u.why : undefined}
              onClick={() => void adopt(u.name)}
              className={cn('shrink-0', busyName === u.name && 'opacity-60')}
            >
              {busyName === u.name ? '接管中…' : '接管'}
            </Button>
          </div>
        ))}
      </div>
    </div>
  )
}

function AddMachineTab({ open }: { open: boolean }) {
  const [info, setInfo] = useState<JoinInfo | null>(null)
  const [err, setErr] = useState('')

  useEffect(() => {
    if (!open) return
    let alive = true
    setErr('')
    apiGet<JoinInfo>('/api/join')
      .then((d) => alive && setInfo(d))
      .catch((e) => alive && setErr((e as Error).message))
    return () => {
      alive = false
    }
  }, [open])

  return (
    <div className="flex min-w-0 flex-col gap-3.5">
      <p className="-mt-1 text-xs leading-relaxed text-muted-foreground">
        在另一台机器上运行下面命令，它就会作为 client 节点加入看板（不改动任何现有会话）。
      </p>

      {err && (
        <div className="rounded-xl border border-[var(--bad)]/25 bg-[var(--bad)]/[0.05] px-3.5 py-3 text-xs break-words [overflow-wrap:anywhere] text-[var(--bad)]">
          {err}
        </div>
      )}

      {!info && !err && (
        <div className="rounded-xl border border-dashed border-border/60 py-8 text-center text-xs text-muted-foreground">
          正在获取接入命令…
        </div>
      )}

      {info && (
        <div className="flex min-w-0 flex-col gap-3">
          {info.enabled && info.command ? (
            <>
              <CopyLine
                label="在新机器上运行（安装并加入）"
                text={`${info.install} && "$HOME/.local/bin/kore" ${info.command.replace(/^kore /, '')}`}
              />
              <CopyLine label="已装过 kore？只需加入" text={info.command} />
            </>
          ) : (
            <>
              <div className="text-muted-foreground rounded-xl border border-border/60 bg-foreground/[0.03] px-3.5 py-2.5 text-xs dark:border-white/[0.08] dark:bg-white/[0.035]">
                服务端未配置 agent token（<span className="font-mono">KORE_AGENT_TOKEN</span>），暂时无法加入新机器。
              </div>
              <CopyLine label="安装 kore" text={info.install} />
            </>
          )}

          <div>
            <div className="text-muted-foreground mb-1.5 text-[11.5px] font-medium">已加入的机器</div>
            {info.clients.length === 0 ? (
              <div className="rounded-xl border border-dashed border-border/60 py-4 text-center text-xs text-muted-foreground">
                还没有其他机器接入
              </div>
            ) : (
              <div className="flex flex-col gap-1.5">
                {info.clients.map((c) => (
                  <div
                    key={c.node_ip}
                    className="flex min-w-0 items-center gap-2.5 overflow-hidden rounded-xl border border-border/55 bg-foreground/[0.02] px-3 py-2 text-xs dark:border-white/[0.07] dark:bg-white/[0.025]"
                  >
                    <span
                      className="size-1.5 shrink-0 rounded-full"
                      style={{ background: c.online ? 'var(--ok)' : 'var(--muted-foreground)' }}
                    />
                    <span className="min-w-0 max-w-[45%] truncate font-medium text-foreground" title={c.hostname || c.node_ip}>
                      {c.hostname || c.node_ip}
                    </span>
                    <span className="text-muted-foreground min-w-0 flex-1 truncate font-mono text-[11px]">{c.node_ip}</span>
                    <span className="text-muted-foreground ml-auto shrink-0 whitespace-nowrap text-[11px]">
                      {c.online ? `${c.sessions} 个会话` : `${c.last_seen_s}s 前离线`}
                    </span>
                  </div>
                ))}
              </div>
            )}
          </div>
        </div>
      )}
    </div>
  )
}

function Field({
  label,
  extra,
  children,
}: {
  label: string
  extra?: React.ReactNode
  children: React.ReactNode
}) {
  return (
    <div className="flex min-w-0 flex-col gap-1.5">
      <div className="flex min-w-0 items-center justify-between gap-2">
        <span className="shrink-0 text-[11.5px] font-medium text-muted-foreground">{label}</span>
        {extra}
      </div>
      {children}
    </div>
  )
}
