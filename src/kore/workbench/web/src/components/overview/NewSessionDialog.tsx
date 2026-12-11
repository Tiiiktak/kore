import { useEffect, useMemo, useState } from 'react'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Segmented } from '@/components/Segmented'
import { useSessionCreate } from '@/hooks/useSessionCreate'
import { DirPicker } from '@/components/DirPicker'
import { useAgentProfiles, type AgentProfile } from '@/lib/agents'
import { apiGet } from '@/lib/api'
import { buildNodes, emptyLabels, nodeName, nodeOrder } from '@/lib/kore'
import type { AgentProvider, SessionRuntime, SessionView } from '@/lib/chat/events'
import type { Roster } from '@/lib/types'
import type { NewSessionPrefill } from '@/lib/ui'
import { cn } from '@/lib/utils'

interface ChatCapabilities {
  ok: boolean
  agy_acp?: { available?: boolean; version?: string; error?: string }
  claude_stream?: { available?: boolean }
  codex_cli?: { available?: boolean }
  native_pty?: { available?: boolean }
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

export function NewSessionDialog({
  open,
  onOpenChange,
  roster,
  prefill = null,
}: {
  open: boolean
  onOpenChange: (v: boolean) => void
  roster: Roster | null
  prefill?: NewSessionPrefill | null
}) {
  const prefix = roster?.prefix || 'kore-'
  const labels = roster?.labels || emptyLabels
  const nodes = useMemo(() => buildNodes(roster?.nodes || []), [roster])
  const ips = useMemo(
    () => Object.keys(nodes).sort((a, b) => (nodeOrder(a, nodes) < nodeOrder(b, nodes) ? -1 : 1)),
    [nodes],
  )

  const allProfiles = useAgentProfiles()
  const enabledProfiles = useMemo(() => {
    const list = allProfiles.filter((p) => p.enabled)
    return list.length > 0 ? list : allProfiles
  }, [allProfiles])

  const [node, setNode] = useState('')
  const [name, setName] = useState('')
  const [cwd, setCwd] = useState('~')
  const [role, setRole] = useState('')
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

  useEffect(() => {
    if (!open) return
    const nextProv: AgentProvider = prefill?.provider || 'claude'
    const matched =
      enabledProfiles.find((p) => p.id === nextProv) ||
      enabledProfiles.find((p) => p.driver === nextProv) ||
      enabledProfiles[0]
    setNode(prefill?.node_ip || '')
    setName('')
    setCwd(prefill?.cwd || '~')
    setRole('')
    setProfileId(matched?.id || 'claude')
    setMode(matched ? profileToLaunchMode(matched) : nextProv === 'shell' ? 'native-pty' : 'tmux-chat')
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
  const structuredAllowed = provider === 'claude' || provider === 'agy' || provider === 'codex'
  const tmuxChatAllowed = provider !== 'shell'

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
    const p = enabledProfiles.find((x) => x.id === nextId)
    if (p) setMode(profileToLaunchMode(p))
  }

  const acpBadge =
    provider === 'agy' && caps?.agy_acp?.available
      ? caps.agy_acp.version
        ? `ACP ${caps.agy_acp.version}`
        : 'ACP 就绪'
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
      binary: activeProfile?.binary || undefined,
      extra_args: activeProfile?.args?.length ? activeProfile.args : undefined,
      env: activeProfile?.env && Object.keys(activeProfile.env).length > 0 ? activeProfile.env : undefined,
    })
    setBusy(false)
    if (ok) onOpenChange(false)
  }

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-[468px]">
        <DialogHeader>
          <DialogTitle>新建会话</DialogTitle>
          <DialogDescription>{modeHint}</DialogDescription>
        </DialogHeader>

        <div className="flex flex-col gap-3.5 py-1">
          {/* Machine chips */}
          <Field label="机器">
            {ips.length === 0 ? (
              <div className="rounded-xl border border-dashed border-border/70 px-3 py-2 text-xs text-muted-foreground">
                暂无可用机器
              </div>
            ) : (
              <div className="scrollbar-sleek flex max-h-24 flex-wrap gap-1.5 overflow-y-auto">
                {ips.map((ip) => {
                  const selected = ip === node
                  const info = nodes[ip]
                  const label = nodeName(ip, nodes, labels)
                  return (
                    <button
                      key={ip}
                      type="button"
                      onClick={() => setNode(ip)}
                      className={cn(
                        'inline-flex items-center gap-1.5 rounded-full border px-3 py-1 text-xs transition-all',
                        selected
                          ? 'border-transparent bg-foreground font-medium text-background shadow-xs'
                          : 'border-border/65 bg-foreground/[0.03] text-muted-foreground hover:border-foreground/20 hover:bg-foreground/[0.06] hover:text-foreground dark:border-white/[0.08] dark:bg-white/[0.035]',
                      )}
                      title={`${label} (${ip})`}
                    >
                      <span>{label}</span>
                      {info?.self && label !== '本机' && (
                        <span
                          className={cn(
                            'rounded-full px-1.5 text-[10px]',
                            selected ? 'bg-background/20 text-background' : 'bg-foreground/[0.06] text-muted-foreground',
                          )}
                        >
                          本机
                        </span>
                      )}
                    </button>
                  )
                })}
              </div>
            )}
          </Field>

          {/* Session name with inline prefix */}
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
                onKeyDown={(e) => e.key === 'Enter' && submit()}
                className="h-full min-w-0 flex-1 bg-transparent pl-0.5 text-sm text-foreground placeholder:text-muted-foreground/75 outline-none"
              />
            </div>
          </Field>

          {/* Agent Profile selector (T3-style multi-instance) */}
          <Field
            label="Agent"
            extra={
              activeProfile &&
              (activeProfile.binary || Object.keys(activeProfile.env || {}).length > 0) ? (
                <span
                  className="max-w-[240px] truncate font-mono text-[10.5px] text-muted-foreground"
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
                      'inline-flex items-center gap-1.5 rounded-full border px-3 py-1 text-xs transition-all',
                      selected
                        ? 'border-transparent bg-foreground font-medium text-background shadow-xs'
                        : 'border-border/65 bg-foreground/[0.03] text-muted-foreground hover:border-foreground/20 hover:bg-foreground/[0.06] hover:text-foreground dark:border-white/[0.08] dark:bg-white/[0.035]',
                    )}
                    title={`${p.name} (${p.driver}${p.binary ? ` · ${p.binary}` : ''})`}
                  >
                    <span>{p.name}</span>
                    {p.name.toLowerCase() !== p.driver && (
                      <span
                        className={cn(
                          'rounded-full px-1.5 font-mono text-[10px]',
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

          {/* Unified Mode selector (runtime + default view) */}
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
                  title: tmuxChatAllowed ? 'tmux 后端 · 默认对话视图' : 'Shell 仅支持终端模式',
                },
                {
                  value: 'structured',
                  label: '原生对话',
                  disabled: !structuredAllowed,
                  title: structuredAllowed
                    ? '无终端原生结构化对话（Claude / AGY / Codex）'
                    : 'Shell 仅支持终端模式',
                },
                { value: 'native-pty', label: 'Native PTY', title: 'Native PTY 后端 · 终端视图' },
              ]}
            />
          </Field>

          {/* Working directory */}
          <Field label="工作目录">
            <DirPicker nodeIp={node} value={cwd} onChange={setCwd} disabled={!node} />
          </Field>

          {/* Compact role note */}
          <Field label="备注（可选）">
            <Input
              value={role}
              onChange={(e) => setRole(e.target.value)}
              placeholder="用途或任务说明"
              onKeyDown={(e) => e.key === 'Enter' && submit()}
            />
          </Field>
        </div>

        <DialogFooter>
          <Button variant="ghost" onClick={() => onOpenChange(false)}>
            取消
          </Button>
          <Button onClick={submit} disabled={busy || !name.trim() || !node}>
            {busy ? '新建中…' : '新建'}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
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
    <div className="flex flex-col gap-1.5">
      <div className="flex items-center justify-between gap-2">
        <span className="text-[11.5px] font-medium text-muted-foreground">{label}</span>
        {extra}
      </div>
      {children}
    </div>
  )
}
