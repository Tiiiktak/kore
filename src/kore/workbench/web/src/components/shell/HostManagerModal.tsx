// REX-50: Host Manager, SSH Bootstrap Wizard, Reverse Agent & QR Pairing,
// Explicit Pause/Resume Host Toggle, Active Tunnel Blocks (-L/-R), and Remote Port Drawer.

import { useCallback, useEffect, useMemo, useState } from 'react'
import {
  ArrowRightLeft,
  Check,
  Copy,
  ExternalLink,
  Globe,
  Import,
  Loader2,
  Pause,
  Play,
  Plus,
  Radio,
  RotateCw,
  Server,
  Terminal,
  Trash2,
} from 'lucide-react'
import { toast } from 'sonner'
import { CopyLine } from '@/components/CopyLine'
import { MobileQrPairCard } from '@/components/common/MobileQrPairCard'
import { Button } from '@/components/ui/button'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import {
  apiGet,
  kPortsList,
  kPost,
  kTunnelClose,
  kTunnelCreate,
  kTunnelsList,
  safeHttpUrl,
  type PortInfo,
  type TunnelRecord,
} from '@/lib/api'
import { copyText } from '@/lib/clipboard'
import { buildNodes, emptyLabels, nodeName, nodeOrder } from '@/lib/kore'
import { paneStore, usePaneState } from '@/lib/pane/store'
import { useRosterCtx } from '@/lib/roster-context'
import { cn } from '@/lib/utils'
import { proxyUrl } from '@/lib/wm/web'

export type HostManagerTab = 'hosts' | 'adopt' | 'tunnels' | 'ports'

interface JoinInfo {
  ok: boolean
  server: string
  install: string
  command: string
  enabled: boolean
  clients: Array<{
    node_ip: string
    hostname: string
    online: boolean
    last_seen_s: number
    sessions: number
  }>
}

interface UnmanagedTmux {
  name: string
  cwd?: string
  windows?: number
  attached?: boolean
  adoptable?: boolean
  why?: string
}

export function HostManagerModal({
  open,
  onOpenChange,
  initialTab = 'hosts',
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  initialTab?: HostManagerTab
}) {
  const { roster, refresh } = useRosterCtx()
  const pane = usePaneState()
  const [tab, setTab] = useState<HostManagerTab>(initialTab)

  // Add-Host Wizard & /api/v2/join state
  const [sshTarget, setSshTarget] = useState('')
  const [copiedId, setCopiedId] = useState('')
  const [joinInfo, setJoinInfo] = useState<JoinInfo | null>(null)
  const [joinErr, setJoinErr] = useState('')

  // Adopt unmanaged tmux state
  const [adoptNodeIp, setAdoptNodeIp] = useState('')
  const [unmanagedList, setUnmanagedList] = useState<UnmanagedTmux[]>([])
  const [unmanagedLoading, setUnmanagedLoading] = useState(false)
  const [unmanagedErr, setUnmanagedErr] = useState('')
  const [adoptingName, setAdoptingName] = useState('')

  // Tunnels state
  const [tunnels, setTunnels] = useState<TunnelRecord[]>([])
  const [tunnelsLoading, setTunnelsLoading] = useState(false)
  const [tunNodeIp, setTunNodeIp] = useState('')
  const [tunDir, setTunDir] = useState<'L' | 'R'>('L')
  const [tunBindPort, setTunBindPort] = useState('0')
  const [tunTargetHost, setTunTargetHost] = useState('127.0.0.1')
  const [tunTargetPort, setTunTargetPort] = useState('3000')
  const [tunCreating, setTunCreating] = useState(false)

  // Remote Ports state
  const [portNodeIp, setPortNodeIp] = useState('')
  const [ports, setPorts] = useState<PortInfo[]>([])
  const [portsLoading, setPortsLoading] = useState(false)

  const prefix = roster?.prefix || 'kore-'
  const labels = roster?.labels || emptyLabels
  const nodes = useMemo(() => buildNodes(roster?.nodes || []), [roster])
  const nodeIps = useMemo(
    () => Object.keys(nodes).sort((a, b) => (nodeOrder(a, nodes) < nodeOrder(b, nodes) ? -1 : 1)),
    [nodes],
  )
  const selfIp = useMemo(
    () => Object.values(nodes).find((n) => n.self)?.ip || nodeIps[0] || '',
    [nodes, nodeIps],
  )

  useEffect(() => {
    if (open) {
      setTab(initialTab)
      if (!tunNodeIp && selfIp) setTunNodeIp(selfIp)
      if (!portNodeIp && selfIp) setPortNodeIp(selfIp)
      if (!adoptNodeIp && selfIp) setAdoptNodeIp(selfIp)
    }
  }, [open, initialTab, selfIp, tunNodeIp, portNodeIp, adoptNodeIp])

  const loadJoinInfo = useCallback(async () => {
    setJoinErr('')
    try {
      const d = await apiGet<JoinInfo>('/api/v2/join')
      setJoinInfo(d)
    } catch (e) {
      setJoinErr((e as Error).message)
    }
  }, [])

  const loadUnmanaged = useCallback(async (ip: string) => {
    if (!ip) return
    setUnmanagedLoading(true)
    setUnmanagedErr('')
    setUnmanagedList([])
    try {
      const d = await apiGet<{ ok: boolean; sessions: UnmanagedTmux[]; error?: string }>(
        '/api/v2/unmanaged?node_ip=' + encodeURIComponent(ip),
      )
      if (!d.ok) throw new Error(d.error || '读取失败')
      setUnmanagedList(d.sessions || [])
    } catch (e) {
      setUnmanagedErr((e as Error).message)
    } finally {
      setUnmanagedLoading(false)
    }
  }, [])

  const handleAdopt = async (name: string) => {
    const targetIp = adoptNodeIp || selfIp
    if (!targetIp || adoptingName) return
    setAdoptingName(name)
    try {
      await kPost('adopt', { node_ip: targetIp, name })
      toast.success('已接管 tmux 会话', { description: `${name} → ${prefix}${name}` })
      setUnmanagedList((prev) => prev.filter((x) => x.name !== name))
      setTimeout(refresh, 1200)
    } catch (e) {
      toast.error('接管失败', { description: (e as Error).message })
    } finally {
      setAdoptingName('')
    }
  }

  const loadTunnels = useCallback(async () => {
    setTunnelsLoading(true)
    try {
      const res = await kTunnelsList()
      if (res.ok && Array.isArray(res.tunnels)) setTunnels(res.tunnels)
    } catch {
      /* v2 server fallback */
    } finally {
      setTunnelsLoading(false)
    }
  }, [])

  const loadPorts = useCallback(async (ip: string) => {
    setPortsLoading(true)
    try {
      const res = await kPortsList(ip || undefined)
      if (res.ok && Array.isArray(res.ports)) setPorts(res.ports)
      else setPorts([])
    } catch {
      setPorts([])
    } finally {
      setPortsLoading(false)
    }
  }, [])

  useEffect(() => {
    if (!open) return
    if (tab === 'hosts') void loadJoinInfo()
    if (tab === 'adopt') void loadUnmanaged(adoptNodeIp || selfIp)
    if (tab === 'tunnels') void loadTunnels()
    if (tab === 'ports') void loadPorts(portNodeIp || selfIp)
  }, [open, tab, loadJoinInfo, loadUnmanaged, adoptNodeIp, loadTunnels, loadPorts, portNodeIp, selfIp])

  const copyCmd = (id: string, text: string) => {
    void copyText(text).then((ok) => {
      if (ok) {
        setCopiedId(id)
        toast.success('已复制命令')
        setTimeout(() => setCopiedId(''), 1500)
      }
    })
  }

  const copyForwardUrl = async (id: string, targetUrl: string) => {
    let urlToCopy = targetUrl
    try {
      const proxied = await proxyUrl(targetUrl)
      urlToCopy = new URL(proxied, window.location.origin).href
    } catch {
      /* fallback to direct targetUrl when wview-ticket is unavailable */
    }
    const ok = await copyText(urlToCopy)
    if (ok) {
      setCopiedId(id)
      toast.success('已复制转发链接', { description: targetUrl })
      setTimeout(() => setCopiedId(''), 1500)
    }
  }

  const serverOrigin = typeof window !== 'undefined' ? window.location.origin : 'http://127.0.0.1:8198'
  const wsServerUrl = serverOrigin.replace(/^http/, 'ws')
  const sshPreviewCmd = `kore node add ssh://${sshTarget.trim() || 'user@devbox'} --reverse`
  const reverseAgentCmd = `kore client --reverse --server ${wsServerUrl} --token "<KORE_AGENT_TOKEN>"`

  const handleCreateTunnel = async (e: React.FormEvent) => {
    e.preventDefault()
    const targetPort = parseInt(tunTargetPort, 10)
    const bindPort = parseInt(tunBindPort || '0', 10)
    if (!tunNodeIp || !Number.isFinite(targetPort) || targetPort <= 0) {
      toast.error('请填写有效的目标主机与端口')
      return
    }
    setTunCreating(true)
    try {
      const res = await kTunnelCreate({
        node_ip: tunNodeIp,
        direction: tunDir,
        bind_port: Number.isFinite(bindPort) ? bindPort : 0,
        target_host: tunTargetHost.trim() || '127.0.0.1',
        target_port: targetPort,
      })
      if (res.ok) {
        toast.success('隧道块已创建', { description: `-${tunDir} :${targetPort}` })
        await loadTunnels()
      }
    } catch (err) {
      toast.error('创建隧道失败', { description: (err as Error).message })
    } finally {
      setTunCreating(false)
    }
  }

  const handleCloseTunnel = async (id: string) => {
    try {
      await kTunnelClose(id)
      toast('已关闭隧道')
      await loadTunnels()
    } catch (err) {
      toast.error('关闭隧道失败', { description: (err as Error).message })
    }
  }

  const HOST_TABS = [
    { id: 'hosts', label: '主机与接入', Icon: Server },
    { id: 'adopt', label: '接管 tmux', Icon: Import },
    { id: 'tunnels', label: '端口隧道', Icon: ArrowRightLeft },
    { id: 'ports', label: '跨节点端口', Icon: Radio },
  ] as const

  const onTabListKeyDown = (e: React.KeyboardEvent<HTMLDivElement>) => {
    if (e.key !== 'ArrowLeft' && e.key !== 'ArrowRight' && e.key !== 'Home' && e.key !== 'End') {
      return
    }
    e.preventDefault()
    const idx = HOST_TABS.findIndex((t) => t.id === tab)
    let nextIdx = idx
    if (e.key === 'ArrowRight') nextIdx = (idx + 1) % HOST_TABS.length
    else if (e.key === 'ArrowLeft') nextIdx = (idx - 1 + HOST_TABS.length) % HOST_TABS.length
    else if (e.key === 'Home') nextIdx = 0
    else if (e.key === 'End') nextIdx = HOST_TABS.length - 1
    setTab(HOST_TABS[nextIdx].id)
  }

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="flex max-h-[90dvh] max-w-[calc(100vw-16px)] flex-col gap-0 overflow-hidden p-0 sm:max-w-[min(680px,calc(100vw-2rem))]">
        <DialogHeader className="shrink-0 border-b px-4 py-3.5 pr-11 sm:px-5">
          <DialogTitle className="flex items-center gap-2 text-[15px]">
            <Server className="size-4 shrink-0 text-[var(--claude)]" />
            <span className="truncate">主机、远端端口与隧道管理</span>
          </DialogTitle>
          <DialogDescription className="text-xs leading-relaxed">
            添加{' '}
            <code className="rounded bg-muted px-1 py-0.5 font-mono text-[11px] text-foreground">
              ssh://
            </code>{' '}
            远端自举节点、管理反向 Agent、暂停/恢复主机以及查看跨节点端口与{' '}
            <code className="rounded bg-muted px-1 py-0.5 font-mono text-[11px] text-foreground">
              -L
            </code>
            /
            <code className="rounded bg-muted px-1 py-0.5 font-mono text-[11px] text-foreground">
              -R
            </code>{' '}
            端口隧道
          </DialogDescription>
        </DialogHeader>

        {/* Tabs */}
        <div
          role="tablist"
          aria-label="主机管理分类"
          onKeyDown={onTabListKeyDown}
          className="flex shrink-0 items-center gap-1 overflow-x-auto border-b border-border/60 bg-foreground/[0.02] px-4 py-2 [scrollbar-width:none] [&::-webkit-scrollbar]:hidden sm:px-5"
        >
          {HOST_TABS.map(({ id, label, Icon }) => {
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

        <div className="scrollbar-sleek min-h-0 flex-1 overflow-y-auto p-4 pb-6 sm:p-5 sm:pb-6">
          {tab === 'hosts' && (
            <div className="flex flex-col gap-5">
              {/* Connected Hosts with Explicit Pause / Resume */}
              <section className="flex flex-col gap-2">
                <div className="flex items-center justify-between">
                  <h3 className="text-xs font-medium text-muted-foreground">
                    集群主机 ({nodeIps.length})
                  </h3>
                  <button
                    type="button"
                    onClick={refresh}
                    className="inline-flex items-center gap-1 text-[11px] text-muted-foreground hover:text-foreground"
                  >
                    <RotateCw className="size-3" />
                    <span>刷新</span>
                  </button>
                </div>
                <div className="flex flex-col gap-1.5">
                  {nodeIps.map((ip) => {
                    const node = nodes[ip]
                    const paused = pane.pausedHosts.includes(ip)
                    const sessCount = (roster?.sessions || []).filter((s) => s.node_ip === ip).length
                    return (
                      <div
                        key={ip}
                        className={cn(
                          'flex items-center justify-between gap-3 rounded-[12px] border border-border/65 px-3 py-2.5 transition-opacity',
                          paused ? 'bg-foreground/[0.02] opacity-60' : 'bg-card/70',
                        )}
                      >
                        <div className="flex min-w-0 items-center gap-2.5">
                          <span
                            className="size-2 shrink-0 rounded-full"
                            style={{ background: paused ? 'var(--st-idle)' : node?.color || 'var(--ok)' }}
                          />
                          <div className="min-w-0">
                            <div className="flex items-center gap-1.5 text-[13px] font-medium text-foreground">
                              <span className="truncate">{nodeName(ip, nodes, labels)}</span>
                              {node?.self && nodeName(ip, nodes, labels) !== '本机' && (
                                <span className="shrink-0 rounded-full bg-foreground/[0.07] px-1.5 py-0.2 text-[10px] font-normal text-muted-foreground">
                                  本机
                                </span>
                              )}
                              {paused && (
                                <span className="rounded-full bg-[var(--warn-bg)] px-1.5 py-0.2 text-[10px] font-normal text-[var(--warn)]">
                                  已暂停连接
                                </span>
                              )}
                            </div>
                            <div className="font-mono text-[11px] text-muted-foreground">
                              {ip} · {sessCount} 个活跃会话
                            </div>
                          </div>
                        </div>

                        {!node?.self && (
                          <Button
                            size="sm"
                            variant={paused ? 'default' : 'outline'}
                            className="h-7 rounded-full text-xs"
                            onClick={() => {
                              const next = paneStore.toggleHostPaused(ip)
                              toast(next ? '已暂停远端主机' : '已恢复主机连接', {
                                description: `${nodeName(ip, nodes, labels)} (${ip})`,
                              })
                              setTimeout(refresh, 350)
                            }}
                          >
                            {paused ? (
                              <>
                                <Play className="size-3" />
                                <span>恢复连接</span>
                              </>
                            ) : (
                              <>
                                <Pause className="size-3" />
                                <span>暂停断开</span>
                              </>
                            )}
                          </Button>
                        )}
                      </div>
                    )
                  })}
                </div>
              </section>

              {/* Absorbed /api/v2/join: Quick Join Command for New Client Nodes */}
              <section className="flex flex-col gap-2.5 rounded-[14px] border border-border/65 bg-foreground/[0.02] p-3.5">
                <div className="flex items-center justify-between gap-2">
                  <div className="flex items-center gap-1.5 text-xs font-semibold text-foreground">
                    <Plus className="size-3.5 shrink-0 text-[var(--claude)]" />
                    <span>添加机器（快速接入命令）</span>
                  </div>
                  <button
                    type="button"
                    onClick={() => void loadJoinInfo()}
                    className="inline-flex items-center gap-1 text-[11px] text-muted-foreground hover:text-foreground"
                  >
                    <RotateCw className="size-3" />
                    <span>刷新</span>
                  </button>
                </div>
                {joinErr ? (
                  <div className="rounded-lg border border-[var(--bad)]/25 bg-[var(--bad)]/[0.05] px-3 py-2 text-xs text-[var(--bad)]">
                    {joinErr}
                  </div>
                ) : !joinInfo ? (
                  <div className="py-3 text-center text-xs text-muted-foreground">正在获取接入命令…</div>
                ) : joinInfo.enabled && joinInfo.command ? (
                  <div className="flex flex-col gap-2.5">
                    <CopyLine
                      label="在新机器上运行（安装并加入）"
                      text={`${joinInfo.install} && "$HOME/.local/bin/kore" ${joinInfo.command.replace(/^kore /, '')}`}
                    />
                    <CopyLine label="已装过 kore？只需加入" text={joinInfo.command} />
                  </div>
                ) : (
                  <div className="flex flex-col gap-2">
                    <div className="text-muted-foreground rounded-lg border border-border/60 bg-foreground/[0.03] px-3 py-2 text-xs">
                      服务端未配置 <span className="font-mono">KORE_AGENT_TOKEN</span>，暂时无法自动生成接入命令。
                    </div>
                    <CopyLine label="安装 kore" text={joinInfo.install} />
                  </div>
                )}
              </section>

              {/* SSH Bootstrap Wizard */}
              <section className="flex flex-col gap-2.5 rounded-[14px] border border-border/65 bg-foreground/[0.02] p-3.5">
                <div className="flex items-center gap-1.5 text-xs font-semibold text-foreground">
                  <Terminal className="size-3.5 shrink-0 text-[var(--claude)]" />
                  <span>
                    一键 SSH 自举远端节点 (
                    <code className="rounded bg-muted px-1 py-0.5 font-mono text-[11px] font-normal text-foreground">
                      ssh://HOST
                    </code>
                    )
                  </span>
                </div>
                <div className="flex items-center gap-2">
                  <Input
                    aria-label="SSH 远端主机地址"
                    value={sshTarget}
                    onChange={(e) => setSshTarget(e.target.value)}
                    placeholder="例如 user@gpu-box 或 ~/.ssh/config 别名"
                    className="h-8 min-w-0 flex-1 font-mono text-xs"
                  />
                  <Button
                    size="sm"
                    variant="outline"
                    className="h-8 shrink-0 rounded-full text-xs"
                    onClick={() => copyCmd('ssh', sshPreviewCmd)}
                  >
                    {copiedId === 'ssh' ? <Check className="size-3.5 text-emerald-500" /> : <Copy className="size-3.5" />}
                    <span>复制命令</span>
                  </Button>
                </div>
                <div className="relative overflow-hidden rounded-lg border border-border bg-muted">
                  <pre className="scrollbar-sleek overflow-x-auto px-3 py-2 pr-8 font-mono text-[11px] text-foreground">
                    {sshPreviewCmd}
                  </pre>
                  <div
                    aria-hidden
                    className="pointer-events-none absolute inset-y-0 right-0 w-7 bg-gradient-to-l from-muted to-transparent"
                  />
                </div>

                <div className="mt-1 flex items-center justify-between gap-2">
                  <span className="text-[11px] font-medium text-muted-foreground">
                    NAT / 无入站端口主机：反向出站 Agent 命令
                  </span>
                  <button
                    type="button"
                    aria-label="复制反向 Agent 命令"
                    onClick={() => copyCmd('rev', reverseAgentCmd)}
                    className="inline-flex shrink-0 items-center gap-1 rounded px-1 text-[11px] text-muted-foreground hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
                  >
                    {copiedId === 'rev' ? <Check className="size-3 text-emerald-500" /> : <Copy className="size-3" />}
                    <span>复制</span>
                  </button>
                </div>
                <div className="relative overflow-hidden rounded-lg border border-border bg-muted">
                  <pre className="scrollbar-sleek overflow-x-auto px-3 py-2 pr-8 font-mono text-[11px] text-foreground">
                    {reverseAgentCmd}
                  </pre>
                  <div
                    aria-hidden
                    className="pointer-events-none absolute inset-y-0 right-0 w-7 bg-gradient-to-l from-muted to-transparent"
                  />
                </div>
              </section>

              {/* QR Pairing (shared MobileQrPairCard) */}
              <MobileQrPairCard variant="section" qrSize={108} />
            </div>
          )}

          {tab === 'adopt' && (
            <div className="flex flex-col gap-3.5">
              <p className="text-xs leading-relaxed text-muted-foreground">
                将机器上未带 <code className="rounded bg-muted px-1 py-0.5 font-mono text-[11px]">{prefix}</code> 前缀的 tmux 会话纳入管理（仅重命名会话，不影响内部进程）。
              </p>

              <div className="flex flex-wrap items-center justify-between gap-2">
                <div className="flex min-w-0 items-center gap-2">
                  <span className="shrink-0 text-xs text-muted-foreground">目标节点</span>
                  <select
                    aria-label="选择扫描 tmux 的节点"
                    value={adoptNodeIp || selfIp}
                    onChange={(e) => {
                      setAdoptNodeIp(e.target.value)
                      void loadUnmanaged(e.target.value)
                    }}
                    className="h-8 min-w-0 max-w-full rounded-lg border border-border/75 bg-background px-2.5 text-xs text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
                  >
                    {nodeIps.map((ip) => {
                      const label = nodeName(ip, nodes, labels)
                      return (
                        <option key={ip} value={ip}>
                          {label === ip ? ip : `${label} (${ip})`}
                        </option>
                      )
                    })}
                  </select>
                </div>
                <Button
                  size="sm"
                  variant="outline"
                  disabled={unmanagedLoading}
                  onClick={() => void loadUnmanaged(adoptNodeIp || selfIp)}
                  className="h-7.5 rounded-full text-xs"
                >
                  <RotateCw className={cn('size-3', unmanagedLoading && 'animate-spin')} />
                  <span>重新扫描</span>
                </Button>
              </div>

              <div className="flex flex-col gap-1.5">
                {unmanagedLoading && (
                  <div className="rounded-[12px] border border-dashed border-border/70 py-8 text-center text-xs text-muted-foreground">
                    正在扫描未纳管 tmux 会话…
                  </div>
                )}
                {unmanagedErr && (
                  <div className="rounded-[12px] border border-[var(--bad)]/25 bg-[var(--bad)]/[0.05] px-3.5 py-4 text-center text-xs text-[var(--bad)]">
                    {unmanagedErr}
                  </div>
                )}
                {!unmanagedLoading && !unmanagedErr && unmanagedList.length === 0 && (
                  <div className="rounded-[12px] border border-dashed border-border/70 py-8 text-center text-xs text-muted-foreground">
                    这台机器上没有未纳管的 tmux 会话
                  </div>
                )}
                {unmanagedList.map((u) => (
                  <div
                    key={u.name}
                    className="flex min-w-0 items-center gap-3 overflow-hidden rounded-[12px] border border-border/65 bg-card/70 px-3.5 py-2.5 transition-colors hover:bg-foreground/[0.04]"
                  >
                    <div className="flex size-8 shrink-0 items-center justify-center rounded-lg bg-foreground/[0.05] text-muted-foreground">
                      <Terminal className="size-3.5" />
                    </div>
                    <div className="min-w-0 flex-1">
                      <div className="truncate font-mono text-[13px] font-medium text-foreground">
                        {u.name}
                      </div>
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
                      disabled={Boolean(adoptingName) || u.adoptable === false}
                      title={u.adoptable === false ? u.why : undefined}
                      onClick={() => void handleAdopt(u.name)}
                      className="h-7 shrink-0 rounded-full text-xs"
                    >
                      {adoptingName === u.name ? '接管中…' : '接管'}
                    </Button>
                  </div>
                ))}
              </div>
            </div>
          )}

          {tab === 'tunnels' && (
            <div className="flex flex-col gap-4">
              {/* Create new -L / -R Tunnel Block */}
              <form
                onSubmit={(e) => void handleCreateTunnel(e)}
                className="flex flex-wrap items-end gap-2 rounded-[14px] border border-border/65 bg-foreground/[0.02] p-3"
              >
                <label className="flex flex-col gap-1 text-[11px] text-muted-foreground">
                  <span>方向</span>
                  <select
                    aria-label="隧道转发方向"
                    value={tunDir}
                    onChange={(e) => setTunDir(e.target.value === 'R' ? 'R' : 'L')}
                    className="h-8 rounded-lg border border-border/75 bg-background px-2 font-mono text-xs text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
                  >
                    <option value="L">-L 本地转发</option>
                    <option value="R">-R 远端转发</option>
                  </select>
                </label>
                <label className="flex min-w-[120px] flex-1 flex-col gap-1 text-[11px] text-muted-foreground">
                  <span>主机</span>
                  <select
                    aria-label="隧道目标主机"
                    value={tunNodeIp}
                    onChange={(e) => setTunNodeIp(e.target.value)}
                    className="h-8 rounded-lg border border-border/75 bg-background px-2 text-xs text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
                  >
                    {nodeIps.map((ip) => (
                      <option key={ip} value={ip}>
                        {nodeName(ip, nodes, labels)}
                      </option>
                    ))}
                  </select>
                </label>
                <label className="flex w-20 flex-col gap-1 text-[11px] text-muted-foreground">
                  <span>绑定端口</span>
                  <Input
                    value={tunBindPort}
                    onChange={(e) => setTunBindPort(e.target.value)}
                    placeholder="0=自动"
                    className="h-8 font-mono text-xs"
                  />
                </label>
                <label className="flex w-28 flex-col gap-1 text-[11px] text-muted-foreground">
                  <span>目标地址</span>
                  <Input
                    value={tunTargetHost}
                    onChange={(e) => setTunTargetHost(e.target.value)}
                    className="h-8 font-mono text-xs"
                  />
                </label>
                <label className="flex w-20 flex-col gap-1 text-[11px] text-muted-foreground">
                  <span>目标端口</span>
                  <Input
                    value={tunTargetPort}
                    onChange={(e) => setTunTargetPort(e.target.value)}
                    className="h-8 font-mono text-xs"
                  />
                </label>
                <Button type="submit" size="sm" disabled={tunCreating} className="h-8 rounded-full text-xs">
                  {tunCreating ? <Loader2 className="size-3 animate-spin" /> : <Plus className="size-3.5" />}
                  <span>新建隧道</span>
                </Button>
              </form>

              {/* Active tunnels list */}
              <div className="flex flex-col gap-1.5">
                <div className="flex items-center justify-between text-xs text-muted-foreground">
                  <span>活跃端口隧道 ({tunnels.length})</span>
                  <button
                    type="button"
                    aria-label="刷新端口隧道列表"
                    onClick={() => void loadTunnels()}
                    className="inline-flex items-center gap-1 rounded px-1 text-[11px] hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
                  >
                    <RotateCw className={cn('size-3', tunnelsLoading && 'animate-spin')} />
                    <span>刷新</span>
                  </button>
                </div>

                {tunnels.length === 0 ? (
                  <div className="rounded-[12px] border border-dashed border-border/70 py-8 text-center text-xs text-muted-foreground">
                    暂无运行中的端口隧道
                  </div>
                ) : (
                  tunnels.map((t) => (
                    <div
                      key={t.tunnel_id}
                      className="flex items-center justify-between gap-3 rounded-[12px] border border-border/65 bg-card/70 px-3 py-2 text-xs"
                    >
                      <div className="min-w-0 flex-1">
                        <div className="flex min-w-0 items-center gap-1.5 font-mono">
                          <span className="shrink-0 rounded bg-foreground/[0.08] px-1.5 py-0.5 text-[10.5px] font-semibold">
                            -{t.direction}
                          </span>
                          <span className="min-w-0 truncate font-medium text-foreground">
                            {t.bind_host}:{t.bind_port} → {t.target_host}:{t.target_port}
                          </span>
                          <span
                            className={cn(
                              'shrink-0 rounded-full px-1.5 py-0.2 text-[10px]',
                              t.state === 'active'
                                ? 'bg-[var(--ok-bg)] text-[var(--ok)]'
                                : t.state === 'orphaned'
                                  ? 'bg-[var(--warn-bg)] text-[var(--warn)]'
                                  : 'bg-foreground/[0.06] text-muted-foreground',
                            )}
                          >
                            {t.state}
                          </span>
                        </div>
                        <div className="mt-0.5 text-[11px] text-muted-foreground">
                          节点 {nodeName(t.node_ip, nodes, labels)} ({t.node_ip})
                          {t.ephemeral_oauth ? ' · OAuth 临时回调隧道' : ''}
                        </div>
                      </div>
                      <button
                        type="button"
                        onClick={() => void handleCloseTunnel(t.tunnel_id)}
                        aria-label="关闭隧道"
                        className="text-muted-foreground hover:bg-[var(--bad-bg)] hover:text-[var(--bad)] flex size-7 shrink-0 items-center justify-center rounded-full"
                      >
                        <Trash2 className="size-3.5" />
                      </button>
                    </div>
                  ))
                )}
              </div>
            </div>
          )}

          {tab === 'ports' && (
            <div className="flex flex-col gap-3 pb-3">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div className="flex min-w-0 items-center gap-2">
                  <span className="shrink-0 text-xs text-muted-foreground">目标节点</span>
                  <select
                    aria-label="选择扫描端口的目标节点"
                    value={portNodeIp}
                    onChange={(e) => {
                      setPortNodeIp(e.target.value)
                      void loadPorts(e.target.value)
                    }}
                    className="h-8 min-w-0 max-w-full rounded-lg border border-border/75 bg-background px-2.5 text-xs text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
                  >
                    {nodeIps.map((ip) => {
                      const label = nodeName(ip, nodes, labels)
                      return (
                        <option key={ip} value={ip}>
                          {label === ip ? ip : `${label} (${ip})`}
                        </option>
                      )
                    })}
                  </select>
                </div>
                <Button
                  size="sm"
                  variant="outline"
                  disabled={portsLoading}
                  onClick={() => void loadPorts(portNodeIp)}
                  className="h-7.5 rounded-full text-xs"
                >
                  <RotateCw className={cn('size-3', portsLoading && 'animate-spin')} />
                  <span>重新探测</span>
                </Button>
              </div>

              {ports.length === 0 ? (
                <div className="rounded-[12px] border border-dashed border-border/70 py-10 text-center text-xs text-muted-foreground">
                  {portsLoading ? '正在探测监听端口…' : '该节点未发现活跃监听服务'}
                </div>
              ) : (
                <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
                  {ports.map((p) => {
                    const targetUrl = `http://${portNodeIp === selfIp ? '127.0.0.1' : portNodeIp}:${p.port}/`
                    return (
                      <div
                        key={`${p.host}:${p.port}`}
                        className="flex items-center justify-between gap-2 rounded-[12px] border border-border/65 bg-card/70 px-3 py-2"
                      >
                        <div className="min-w-0">
                          <div className="flex items-center gap-1.5 font-mono text-xs font-semibold text-foreground">
                            <span className="size-1.5 rounded-full bg-emerald-500" />
                            <span>:{p.port}</span>
                          </div>
                          <div className="truncate font-mono text-[11px] text-muted-foreground">
                            {p.process || p.host}
                            {p.pid ? ` · pid ${p.pid}` : ''}
                          </div>
                        </div>
                        <div className="flex shrink-0 items-center gap-1">
                          <Button
                            size="sm"
                            variant="outline"
                            className="h-7 rounded-full px-2.5 text-[11px]"
                            onClick={() => {
                              paneStore.setMainMode('workbench')
                              paneStore.openBrowser(targetUrl, { split: 'right' })
                              onOpenChange(false)
                            }}
                          >
                            <Globe className="size-3" />
                            <span>预览</span>
                          </Button>
                          <button
                            type="button"
                            title="复制转发链接"
                            aria-label={`复制 :${p.port} 转发链接`}
                            onClick={() => void copyForwardUrl(`port:${portNodeIp}:${p.port}`, targetUrl)}
                            className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground flex size-7 items-center justify-center rounded-full"
                          >
                            {copiedId === `port:${portNodeIp}:${p.port}` ? (
                              <Check className="size-3 text-emerald-500" />
                            ) : (
                              <Copy className="size-3" />
                            )}
                          </button>
                          <button
                            type="button"
                            title="新标签打开"
                            aria-label={`在新标签页打开 :${p.port}`}
                            onClick={() => {
                              const safe = safeHttpUrl(targetUrl)
                              if (safe) window.open(safe, '_blank', 'noopener,noreferrer')
                            }}
                            className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground flex size-7 items-center justify-center rounded-full focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
                          >
                            <ExternalLink className="size-3" />
                          </button>
                        </div>
                      </div>
                    )
                  })}
                </div>
              )}
            </div>
          )}
        </div>
      </DialogContent>
    </Dialog>
  )
}
