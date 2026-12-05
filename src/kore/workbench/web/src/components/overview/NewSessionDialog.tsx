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
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import { Segmented } from '@/components/Segmented'
import { useSessionCreate } from '@/hooks/useSessionCreate'
import { DirPicker } from '@/components/DirPicker'
import { apiGet } from '@/lib/api'
import { buildNodes, emptyLabels, nodeName, nodeOrder } from '@/lib/kore'
import type { AgentProvider, SessionRuntime, SessionView } from '@/lib/chat/events'
import type { Roster } from '@/lib/types'

interface ChatCapabilities {
  ok: boolean
  agy_acp?: { available?: boolean; version?: string; error?: string }
  claude_stream?: { available?: boolean }
  codex_cli?: { available?: boolean }
  native_pty?: { available?: boolean }
}

const PROVIDER_OPTIONS: Array<{ value: AgentProvider; label: string }> = [
  { value: 'claude', label: 'Claude' },
  { value: 'agy', label: 'AGY' },
  { value: 'codex', label: 'Codex' },
  { value: 'shell', label: 'Shell' },
]

// Create a new kore session from the overview, via the shared create flow (useSessionCreate).
// It doesn't open the session — the card appears in the overview once the roster catches up.
export function NewSessionDialog({
  open,
  onOpenChange,
  roster,
}: {
  open: boolean
  onOpenChange: (v: boolean) => void
  roster: Roster | null
}) {
  const prefix = roster?.prefix || 'kore-'
  const labels = roster?.labels || emptyLabels
  const nodes = useMemo(() => buildNodes(roster?.nodes || []), [roster])
  const ips = useMemo(() => Object.keys(nodes).sort((a, b) => (nodeOrder(a, nodes) < nodeOrder(b, nodes) ? -1 : 1)), [nodes])

  const [node, setNode] = useState('')
  const [name, setName] = useState('')
  const [cwd, setCwd] = useState('~')
  const [role, setRole] = useState('')
  const [provider, setProvider] = useState<AgentProvider>('claude')
  const [runtime, setRuntime] = useState<SessionRuntime>('tmux')
  const [view, setView] = useState<SessionView>('terminal')
  const [capsState, setCapsState] = useState<{ node: string; data: ChatCapabilities } | null>(null)
  const [busy, setBusy] = useState(false)
  const create = useSessionCreate()

  // Reset only when the dialog OPENS. `nodes`/`ips` are rebuilt on every roster poll (~6s),
  // so keying the reset on them wiped whatever the user had picked or typed mid-dialog.
  useEffect(() => {
    if (!open) return
    setNode('')
    setName('')
    setCwd('~')
    setRole('')
    setProvider('claude')
    setRuntime('tmux')
    setView('terminal')
    setCapsState(null)
  }, [open])
  // Default machine: once the list is there and nothing is picked yet (also covers a
  // roster that was still loading when the dialog opened).
  useEffect(() => {
    if (open && !node && ips.length) setNode(ips.find((i) => nodes[i]?.self) || ips[0])
  }, [open, node, ips, nodes])

  // Probe agent/runtime capabilities on node change while open.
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

  const structuredAllowed = provider === 'claude' || provider === 'agy'
  const effectiveRuntime: SessionRuntime = !structuredAllowed && runtime === 'structured' ? 'tmux' : runtime
  const effectiveView: SessionView = effectiveRuntime === 'structured' ? 'chat' : view

  const handleProviderChange = (next: AgentProvider) => {
    setProvider(next)
    if ((next === 'codex' || next === 'shell') && runtime === 'structured') {
      setRuntime('tmux')
    }
  }

  const handleRuntimeChange = (next: SessionRuntime) => {
    setRuntime(next)
    if (next === 'structured') {
      setView('chat')
    }
  }

  const acpBadge = caps?.agy_acp?.available
    ? caps.agy_acp.version
      ? `ACP ${caps.agy_acp.version}`
      : 'ACP 就绪'
    : null

  const description =
    effectiveRuntime === 'structured'
      ? '在选定机器上创建原生对话会话（ACP / Stream，无终端直接对话）。'
      : effectiveRuntime === 'native-pty'
        ? '在选定机器上通过 Native PTY 启动会话。'
        : '在选定机器上建一个 tmux session 并输入启动命令（不自动回车）。'

  const submit = async () => {
    setBusy(true)
    const ok = await create.run(node, name, cwd, role, {
      provider,
      runtime: effectiveRuntime,
      view: effectiveView,
    })
    setBusy(false)
    if (ok) onOpenChange(false)
  }

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-[500px]">
        <DialogHeader>
          <DialogTitle>新建 session</DialogTitle>
          <DialogDescription>{description}</DialogDescription>
        </DialogHeader>
        <div className="flex flex-col gap-3 py-1">
          <Field label="机器">
            <Select value={node} onValueChange={setNode}>
              <SelectTrigger className="w-full">
                <SelectValue placeholder="选择机器" />
              </SelectTrigger>
              <SelectContent>
                {ips.map((ip) => (
                  <SelectItem key={ip} value={ip}>
                    {nodeName(ip, nodes, labels)} · {ip}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </Field>
          <Field label={`名字（自动加 ${prefix} 前缀）`}>
            <Input
              value={name}
              onChange={(e) => setName(e.target.value)}
              placeholder="worker1"
              autoFocus
              onKeyDown={(e) => e.key === 'Enter' && submit()}
            />
          </Field>
          <Field label="Agent">
            <Segmented
              ariaLabel="选择 Agent"
              value={provider}
              onChange={handleProviderChange}
              options={PROVIDER_OPTIONS}
              className="self-start"
            />
          </Field>
          <Field
            label="运行后端"
            extra={
              acpBadge ? (
                <span className="bg-muted text-muted-foreground rounded px-1.5 py-0.5 font-mono text-[10px]">
                  {acpBadge}
                </span>
              ) : null
            }
          >
            <Segmented
              ariaLabel="选择运行后端"
              value={effectiveRuntime}
              onChange={handleRuntimeChange}
              className="self-start"
              options={[
                { value: 'tmux', label: 'tmux' },
                {
                  value: 'structured',
                  label: '原生对话 (ACP/Stream)',
                  disabled: !structuredAllowed,
                  title: structuredAllowed ? '原生结构化对话后端' : '仅 Claude 和 AGY 支持原生对话',
                },
                { value: 'native-pty', label: 'Native PTY' },
              ]}
            />
          </Field>
          <Field label="默认视图">
            <Segmented
              ariaLabel="选择默认视图"
              value={effectiveView}
              onChange={setView}
              className="self-start"
              options={[
                {
                  value: 'terminal',
                  label: '终端',
                  disabled: effectiveRuntime === 'structured',
                  title: effectiveRuntime === 'structured' ? '原生对话模式仅支持会话视图' : '默认打开终端视图',
                },
                { value: 'chat', label: '会话', title: '默认打开会话视图' },
              ]}
            />
          </Field>
          <Field label="工作目录">
            <DirPicker nodeIp={node} value={cwd} onChange={setCwd} disabled={!node} />
          </Field>
          <Field label="角色说明（可空，仅备注）">
            <Input value={role} onChange={(e) => setRole(e.target.value)} placeholder="做什么用的" />
          </Field>
        </div>
        <DialogFooter>
          <Button variant="outline" onClick={() => onOpenChange(false)}>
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

function Field({ label, extra, children }: { label: string; extra?: React.ReactNode; children: React.ReactNode }) {
  return (
    <div className="flex flex-col gap-1.5">
      <div className="flex items-center justify-between gap-2">
        <span className="text-muted-foreground text-xs">{label}</span>
        {extra}
      </div>
      {children}
    </div>
  )
}
