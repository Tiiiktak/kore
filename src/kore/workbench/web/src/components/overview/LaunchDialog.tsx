// Converged compatibility bridge for legacy `openLaunch(...)` callers:
// - `adopt` / `machine` delegate cleanly to the single unified `HostManagerModal`.
// - `new` renders a zero-friction REX launcher backed by `useSessionLauncher` (optional custom name,
//   dynamic Agent Profiles, native-pty / tmux / structured runtime, no mandatory naming gate).
import { useEffect, useMemo, useState } from 'react'
import { Loader2, Server, Terminal, X } from 'lucide-react'
import { Button } from '@/components/ui/button'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogTitle,
} from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import { DirPicker } from '@/components/DirPicker'
import { BrandIcon } from '@/components/shell/ProgramIcon'
import { useSessionLauncher } from '@/hooks/useSessionLauncher'
import { useAgentProfiles, type AgentProfile } from '@/lib/agents'
import type { RuntimeMode } from '@/lib/contracts.generated'
import { buildNodes, emptyLabels, nodeName, nodeOrder } from '@/lib/kore'
import type { AgentProvider } from '@/lib/chat/events'
import { isTerminalOnlyProvider, useProviderCapabilities } from '@/lib/runtime/client-runtime'
import { defaultCwdGet } from '@/lib/term/settings'
import type { Roster } from '@/lib/types'
import { setUi, useUi } from '@/lib/ui'
import { cn } from '@/lib/utils'

type RuntimeChoice = 'native-pty' | 'tmux' | 'structured'

const RUNTIME_MODE_OPTIONS: Array<{ value: RuntimeMode | ''; label: string }> = [
  { value: '', label: '默认权限' },
  { value: 'approval-required', label: '需审批' },
  { value: 'auto-accept-edits', label: '自动编辑' },
  { value: 'auto', label: '自动' },
  { value: 'full-access', label: '完全访问' },
]

export function LaunchDialog({
  roster,
  onAdopted: _onAdopted,
}: {
  roster: Roster | null
  onAdopted: () => void
}) {
  const { launchOpen: open, launchTab: tab, launchPrefill: prefill } = useUi()
  const allProfiles = useAgentProfiles()
  const launcher = useSessionLauncher()

  const enabledProfiles = useMemo(() => {
    const list = allProfiles.filter((p) => p.enabled)
    return list.length > 0 ? list : allProfiles
  }, [allProfiles])

  const labels = roster?.labels || emptyLabels
  const nodes = useMemo(() => buildNodes(roster?.nodes || []), [roster])
  const ips = useMemo(
    () => Object.keys(nodes).sort((a, b) => (nodeOrder(a, nodes) < nodeOrder(b, nodes) ? -1 : 1)),
    [nodes],
  )

  // Delegate legacy `adopt` and `machine` requests directly to the unified HostManagerModal
  useEffect(() => {
    if (!open) return
    if (tab === 'adopt' || tab === 'machine') {
      setUi({ launchOpen: false, launchPrefill: null })
      window.dispatchEvent(
        new CustomEvent('kore:open-host-manager', {
          detail: { tab: tab === 'adopt' ? 'adopt' : 'hosts' },
        }),
      )
    }
  }, [open, tab])

  const [node, setNode] = useState('')
  const [cwd, setCwd] = useState('~')
  const [customName, setCustomName] = useState('')
  const [profileId, setProfileId] = useState('shell')
  const [runtime, setRuntime] = useState<RuntimeChoice>('native-pty')
  const [model, setModel] = useState('')
  const [runtimeMode, setRuntimeMode] = useState<RuntimeMode | ''>('')

  const activeProfile: AgentProfile | undefined = useMemo(
    () => enabledProfiles.find((p) => p.id === profileId) || enabledProfiles[0],
    [enabledProfiles, profileId],
  )
  const provider: AgentProvider = activeProfile?.driver || 'shell'
  const terminalOnly = isTerminalOnlyProvider(provider)
  const providerCaps = useProviderCapabilities(provider)

  useEffect(() => {
    if (!open || tab !== 'new') return
    const target = launcher.resolveTarget({
      nodeIp: prefill?.node_ip,
      cwd: prefill?.cwd,
    })
    const wantProv = (prefill?.provider || 'shell') as AgentProvider
    const matched =
      enabledProfiles.find((p) => p.id === wantProv) ||
      enabledProfiles.find((p) => p.driver === wantProv) ||
      enabledProfiles.find((p) => p.driver === 'shell') ||
      enabledProfiles[0]
    setNode(target.nodeIp)
    setCwd(prefill?.cwd || defaultCwdGet() || '~')
    setCustomName('')
    setModel('')
    setRuntimeMode('')
    setProfileId(matched?.id || 'shell')
    setRuntime(
      matched?.driver === 'shell'
        ? 'native-pty'
        : ((matched?.default_runtime as RuntimeChoice) || 'native-pty'),
    )
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, tab, prefill])

  if (!open || tab !== 'new') return null

  const close = () => setUi({ launchOpen: false, launchPrefill: null })

  const handleSubmit = async () => {
    const effectiveRuntime: RuntimeChoice =
      terminalOnly && runtime === 'structured' ? 'native-pty' : runtime
    const res = await launcher.launch({
      nodeIp: node || undefined,
      cwd: cwd.trim() || '~',
      name: customName.trim(),
      provider,
      runtime: effectiveRuntime,
      view:
        effectiveRuntime === 'structured'
          ? 'chat'
          : !terminalOnly && activeProfile?.default_view === 'chat'
            ? 'chat'
            : 'terminal',
      profile_id: activeProfile?.id,
      binary: activeProfile?.binary || undefined,
      extra_args: activeProfile?.args?.length ? activeProfile.args : undefined,
      env: activeProfile?.env && Object.keys(activeProfile.env).length ? activeProfile.env : undefined,
      model: !terminalOnly ? model.trim() || undefined : undefined,
      runtime_mode: !terminalOnly ? runtimeMode || undefined : undefined,
      asNewWorkspace: true,
    })
    if (res.ok) close()
  }

  return (
    <Dialog open onOpenChange={(v) => !v && close()}>
      <DialogContent showCloseButton={false} className="gap-4 sm:max-w-[468px]">
        <div className="flex items-center justify-between gap-2">
          <div>
            <DialogTitle className="flex items-center gap-2 text-[15px]">
              <Terminal className="size-4 text-[var(--claude)]" />
              <span>新建终端 / 会话</span>
            </DialogTitle>
            <DialogDescription className="mt-0.5 text-xs">
              留空名称即自动创建；可选择 Agent、运行时与启动目录。
            </DialogDescription>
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

        <div className="flex flex-col gap-3">
          {/* Machine pills */}
          <div className="flex flex-col gap-1.5">
            <span className="text-[11.5px] font-medium text-muted-foreground">机器</span>
            <div className="scrollbar-sleek flex max-h-20 flex-wrap items-center gap-1.5 overflow-y-auto">
              {ips.map((ip) => {
                const active = ip === node
                return (
                  <button
                    key={ip}
                    type="button"
                    onClick={() => {
                      if (ip !== node) {
                        setNode(ip)
                        setCwd('~')
                      }
                    }}
                    className={cn(
                      'inline-flex items-center gap-1.5 rounded-full border px-3 py-1 text-xs transition-colors',
                      active
                        ? 'border-transparent bg-foreground font-medium text-background'
                        : 'border-border/65 bg-foreground/[0.03] text-muted-foreground hover:text-foreground',
                    )}
                  >
                    <Server className="size-3 opacity-70" />
                    <span>{nodeName(ip, nodes, labels)}</span>
                  </button>
                )
              })}
            </div>
          </div>

          {/* Dynamic Agent Profile picker */}
          <div className="flex flex-col gap-1.5">
            <span className="text-[11.5px] font-medium text-muted-foreground">启动类型</span>
            <div className="flex flex-wrap gap-1.5">
              {enabledProfiles.map((p) => {
                const active = activeProfile?.id === p.id
                return (
                  <button
                    key={p.id}
                    type="button"
                    onClick={() => {
                      setProfileId(p.id)
                      setRuntime(
                        isTerminalOnlyProvider(p.driver)
                          ? p.default_runtime === 'tmux'
                            ? 'tmux'
                            : 'native-pty'
                          : (p.default_runtime as RuntimeChoice) || 'native-pty',
                      )
                    }}
                    className={cn(
                      'inline-flex h-8 items-center gap-1.5 rounded-lg border px-2.5 text-xs transition-colors',
                      active
                        ? 'border-foreground/30 bg-foreground font-medium text-background'
                        : 'border-border/65 bg-card text-foreground hover:bg-accent',
                    )}
                  >
                    <BrandIcon name={p.driver} size={13} colored={!active} />
                    <span>{p.name}</span>
                  </button>
                )
              })}
            </div>
          </div>

          {/* Runtime */}
          <div className="flex flex-col gap-1.5">
            <span className="text-[11.5px] font-medium text-muted-foreground">运行时</span>
            <div className="inline-flex items-center gap-0.5 rounded-lg bg-foreground/[0.05] p-0.5">
              {(
                [
                  { id: 'native-pty', label: 'Native PTY', disabled: false },
                  { id: 'tmux', label: 'tmux', disabled: false },
                  { id: 'structured', label: '原生对话', disabled: terminalOnly },
                ] as const
              ).map((rt) => (
                <button
                  key={rt.id}
                  type="button"
                  disabled={rt.disabled}
                  onClick={() => setRuntime(rt.id)}
                  className={cn(
                    'flex-1 rounded-md px-2.5 py-1.5 text-xs transition-colors disabled:pointer-events-none disabled:opacity-35',
                    runtime === rt.id
                      ? 'bg-background font-medium text-foreground shadow-2xs dark:bg-white/[0.14]'
                      : 'text-muted-foreground hover:text-foreground',
                  )}
                >
                  {rt.label}
                </button>
              ))}
            </div>
          </div>

          {/* Working Directory */}
          <div className="flex flex-col gap-1.5">
            <span className="text-[11.5px] font-medium text-muted-foreground">工作目录</span>
            <DirPicker nodeIp={node} value={cwd} onChange={setCwd} disabled={!node} />
          </div>

          {/* Optional name & model / permission */}
          <div className="grid grid-cols-2 gap-2">
            <div className="flex flex-col gap-1">
              <span className="text-[11px] font-medium text-muted-foreground">会话名（可选）</span>
              <Input
                value={customName}
                onChange={(e) => setCustomName(e.target.value)}
                placeholder="留空自动生成"
                className="h-8 text-xs"
                onKeyDown={(e) => e.key === 'Enter' && void handleSubmit()}
              />
            </div>
            {!terminalOnly && (
              <div className="flex flex-col gap-1">
                <span className="text-[11px] font-medium text-muted-foreground">权限模式</span>
                <select
                  aria-label="权限模式"
                  value={runtimeMode}
                  onChange={(e) => setRuntimeMode(e.target.value as RuntimeMode | '')}
                  className="h-8 rounded-md border border-border/75 bg-background px-2 text-xs text-foreground outline-none focus:border-ring"
                >
                  {RUNTIME_MODE_OPTIONS.map((opt) => (
                    <option key={opt.value} value={opt.value}>
                      {opt.label}
                    </option>
                  ))}
                </select>
              </div>
            )}
          </div>

          {!terminalOnly && (
            <div className="flex flex-col gap-1">
              <span className="text-[11px] font-medium text-muted-foreground">模型覆盖（可选）</span>
              <Input
                value={model}
                onChange={(e) => setModel(e.target.value)}
                list="kore-launch-models"
                placeholder="留空使用默认模型"
                className="h-8 font-mono text-xs"
              />
              {providerCaps.default_models.length > 0 && (
                <datalist id="kore-launch-models">
                  {providerCaps.default_models.map((m) => (
                    <option key={m} value={m} />
                  ))}
                </datalist>
              )}
            </div>
          )}
        </div>

        <DialogFooter>
          <Button variant="ghost" onClick={close}>
            取消
          </Button>
          <Button onClick={() => void handleSubmit()} disabled={launcher.busy || !node}>
            {launcher.busy && <Loader2 className="size-3.5 animate-spin" />}
            <span>{launcher.busy ? '启动中…' : '启动'}</span>
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
