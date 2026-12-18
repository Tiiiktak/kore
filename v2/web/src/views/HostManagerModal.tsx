import { useCallback, useEffect, useState, type FormEvent } from 'react'
import { ArrowRightLeft, Bell, Copy, Globe, Plus, RefreshCw, Server, Trash2, X } from 'lucide-react'
import { toast } from 'sonner'
import { apiGet, apiPost } from '@/core/api'
import { appStore, useAppStore } from '@/core/store'
import type { TunnelInfo } from '@/core/types'
import { cn } from '@/core/utils'
import { HostNotifyTab } from '@/views/HostNotifyTab'
import { HostRelayTab } from '@/views/HostRelayTab'
import { copyText, errMsg, formatBytes, formatRelTime } from '@/views/viewUtils'

type TabId = 'peers' | 'tunnels' | 'relay' | 'notify'
interface PeerRow {
  node_ip: string
  hostname: string
  label: string
  base_url: string
  sessions: number
  last_seen: number
}

export function HostManagerModal({ open, onClose }: { open: boolean; onClose: () => void }) {
  const { roster } = useAppStore()
  const [tab, setTab] = useState<TabId>('peers')
  const [peers, setPeers] = useState<PeerRow[]>([])
  const [joinCmd, setJoinCmd] = useState('')
  const [peerUrl, setPeerUrl] = useState('')
  const [peerLabel, setPeerLabel] = useState('')
  const [peerToken, setPeerToken] = useState('')
  const [tunnels, setTunnels] = useState<TunnelInfo[]>([])
  const [listenPort, setListenPort] = useState('')
  const [targetHost, setTargetHost] = useState('127.0.0.1')
  const [targetPort, setTargetPort] = useState('')
  const [tunnelNode, setTunnelNode] = useState('')
  const [busy, setBusy] = useState(false)

  const loadPeers = useCallback(async () => {
    try {
      const [pRes, jRes] = await Promise.all([
        apiGet<{ ok: boolean; peers?: PeerRow[] }>('/api/v2/peers'),
        apiGet<{ ok: boolean; command?: string }>('/api/v2/join'),
      ])
      if (pRes.ok) setPeers(pRes.peers ?? [])
      if (jRes.ok && jRes.command) setJoinCmd(jRes.command)
    } catch (e) {
      toast.error(errMsg(e))
    }
  }, [])

  const loadTunnels = useCallback(async () => {
    try {
      const res = await apiGet<{ ok: boolean; tunnels?: TunnelInfo[] }>('/api/v2/tunnels')
      if (res.ok) setTunnels(res.tunnels ?? [])
    } catch (e) {
      toast.error(errMsg(e))
    }
  }, [])

  useEffect(() => {
    if (!open) return
    if (tab === 'peers') void loadPeers()
    if (tab === 'tunnels') void loadTunnels()
  }, [open, tab, loadPeers, loadTunnels])

  useEffect(() => {
    if (!open) return
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose()
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [open, onClose])

  if (!open) return null
  const nodes = roster?.nodes ?? []

  async function handleAddPeer(e: FormEvent) {
    e.preventDefault()
    if (!peerUrl.trim()) return
    setBusy(true)
    try {
      const res = await apiPost<{ ok: boolean; error?: string }>('/api/v2/peers', {
        action: 'add',
        url: peerUrl.trim(),
        label: peerLabel.trim() || undefined,
        token: peerToken.trim() || undefined,
      })
      if (!res.ok) throw new Error(res.error || '添加节点失败')
      toast.success('节点已添加')
      setPeerUrl('')
      setPeerLabel('')
      setPeerToken('')
      await Promise.all([loadPeers(), appStore.refreshRoster()])
    } catch (e) {
      toast.error(errMsg(e))
    } finally {
      setBusy(false)
    }
  }

  async function handleRemovePeer(nodeIp: string) {
    try {
      const res = await apiPost<{ ok: boolean; error?: string }>('/api/v2/peers', {
        action: 'remove',
        node_ip: nodeIp,
      })
      if (!res.ok) throw new Error(res.error || '移除节点失败')
      toast.success(`已移除节点 ${nodeIp}`)
      await Promise.all([loadPeers(), appStore.refreshRoster()])
    } catch (e) {
      toast.error(errMsg(e))
    }
  }

  async function handleCreateTunnel(e: FormEvent) {
    e.preventDefault()
    const lp = Number(listenPort)
    const tp = Number(targetPort)
    if (!lp || !tp) {
      toast.error('请填写有效的监听端口和目标端口')
      return
    }
    setBusy(true)
    try {
      const res = await apiPost<{ ok: boolean; tunnels?: TunnelInfo[]; error?: string }>(
        '/api/v2/tunnels',
        {
          action: 'create',
          listen_port: lp,
          target_host: targetHost.trim() || '127.0.0.1',
          target_port: tp,
          node_ip: tunnelNode || undefined,
        },
      )
      if (!res.ok) throw new Error(res.error || '创建隧道失败')
      toast.success(`隧道 :${lp} → ${targetHost}:${tp} 已开启`)
      setListenPort('')
      setTargetPort('')
      setTunnels(res.tunnels ?? [])
    } catch (e) {
      toast.error(errMsg(e))
    } finally {
      setBusy(false)
    }
  }

  async function handleDeleteTunnel(id: string) {
    try {
      const res = await apiPost<{ ok: boolean; tunnels?: TunnelInfo[]; error?: string }>(
        '/api/v2/tunnels',
        { action: 'delete', id },
      )
      if (!res.ok) throw new Error(res.error || '删除隧道失败')
      toast.success('端口转发已关闭')
      setTunnels(res.tunnels ?? tunnels.filter((t) => t.id !== id))
    } catch (e) {
      toast.error(errMsg(e))
    }
  }

  const tabs: Array<{ id: TabId; label: string; icon: typeof Server }> = [
    { id: 'peers', label: '节点与接入', icon: Server },
    { id: 'tunnels', label: '端口转发', icon: ArrowRightLeft },
    { id: 'relay', label: '远程 Relay & 配对', icon: Globe },
    { id: 'notify', label: '消息通知', icon: Bell },
  ]

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/60 p-3 backdrop-blur-[2px] sm:p-4"
      onMouseDown={(e) => e.target === e.currentTarget && onClose()}
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-label="主机与网络管理"
        className="flex max-h-[90dvh] w-[min(680px,calc(100vw-16px))] flex-col overflow-hidden rounded-[20px] border border-border bg-popover text-popover-foreground shadow-2xl"
      >
        <div className="flex shrink-0 items-start justify-between gap-3 border-b border-border/60 px-5 py-3.5">
          <div className="min-w-0">
            <div className="flex items-center gap-2 text-[15px] font-semibold text-foreground">
              <Server className="size-4 shrink-0 text-[var(--claude)]" />
              <span className="truncate">主机与网络管理</span>
            </div>
            <p className="mt-0.5 text-xs text-muted-foreground">
              接入多机集群节点、管理端口隧道、Outbound Relay 远程配对与消息推送。
            </p>
          </div>
          <button
            type="button"
            onClick={onClose}
            aria-label="关闭主机管理"
            className="flex size-7 shrink-0 items-center justify-center rounded-full text-muted-foreground transition-colors hover:bg-accent hover:text-foreground cursor-pointer"
          >
            <X className="size-4" />
          </button>
        </div>

        <div
          role="tablist"
          aria-label="主机管理分类"
          className="flex shrink-0 items-center gap-1 overflow-x-auto border-b border-border/60 bg-muted/25 px-5 py-2 [scrollbar-width:none]"
        >
          {tabs.map((t) => {
            const Icon = t.icon
            const active = tab === t.id
            return (
              <button
                key={t.id}
                type="button"
                role="tab"
                aria-selected={active}
                onClick={() => setTab(t.id)}
                className={cn(
                  'inline-flex h-8 shrink-0 items-center gap-1.5 rounded-full px-3 text-xs font-medium whitespace-nowrap transition-colors cursor-pointer',
                  active
                    ? 'bg-primary text-primary-foreground'
                    : 'text-muted-foreground hover:bg-accent hover:text-foreground',
                )}
              >
                <Icon className="size-3.5 shrink-0" />
                <span>{t.label}</span>
              </button>
            )
          })}
        </div>

        <div className="scrollbar-sleek min-h-0 flex-1 overflow-y-auto p-5 pb-6">
          {tab === 'peers' && (
            <div className="flex flex-col gap-4">
              {joinCmd && (
                <section className="flex flex-col gap-2 rounded-[14px] border border-border/70 bg-muted/35 p-3.5">
                  <div className="flex items-center justify-between text-xs">
                    <span className="font-semibold text-foreground">快速接入新主机 (--join)</span>
                    <button
                      type="button"
                      onClick={() => void copyText(joinCmd, '接入命令已复制')}
                      className="inline-flex items-center gap-1 rounded-full border border-border bg-card px-2.5 py-0.5 text-[11px] font-medium text-foreground transition-colors hover:bg-accent cursor-pointer"
                    >
                      <Copy className="size-3" />
                      <span>复制命令</span>
                    </button>
                  </div>
                  <pre className="scrollbar-sleek overflow-x-auto rounded-lg border border-border bg-background px-3 py-2 font-mono text-[11px] text-foreground">
                    {joinCmd}
                  </pre>
                </section>
              )}

              <form
                onSubmit={handleAddPeer}
                className="grid grid-cols-1 gap-2 rounded-[14px] border border-border/70 bg-muted/35 p-3 sm:grid-cols-12"
              >
                <input
                  type="text"
                  value={peerUrl}
                  onChange={(e) => setPeerUrl(e.target.value)}
                  placeholder="http://10.0.0.2:8198"
                  className="h-8 rounded-lg border border-border bg-background px-2.5 font-mono text-xs text-foreground placeholder:text-muted-foreground/70 outline-none focus:border-foreground/30 sm:col-span-5"
                />
                <input
                  type="text"
                  value={peerLabel}
                  onChange={(e) => setPeerLabel(e.target.value)}
                  placeholder="节点备注名"
                  className="h-8 rounded-lg border border-border bg-background px-2.5 text-xs text-foreground placeholder:text-muted-foreground/70 outline-none focus:border-foreground/30 sm:col-span-3"
                />
                <input
                  type="password"
                  value={peerToken}
                  onChange={(e) => setPeerToken(e.target.value)}
                  placeholder="Token (可选)"
                  className="h-8 rounded-lg border border-border bg-background px-2 font-mono text-xs text-foreground placeholder:text-muted-foreground/70 outline-none focus:border-foreground/30 sm:col-span-2"
                />
                <button
                  type="submit"
                  disabled={busy || !peerUrl.trim()}
                  className="inline-flex h-8 items-center justify-center gap-1 rounded-full bg-primary px-3 text-xs font-medium text-primary-foreground transition-opacity hover:opacity-90 disabled:opacity-45 cursor-pointer sm:col-span-2"
                >
                  <Plus className="size-3.5" />
                  <span>添加</span>
                </button>
              </form>

              <div className="flex flex-col gap-1.5">
                <div className="text-xs font-medium text-muted-foreground">
                  已连接远端节点 ({peers.length})
                </div>
                {peers.map((p) => (
                  <div
                    key={p.node_ip}
                    className="flex items-center gap-3 rounded-[12px] border border-border/65 bg-card/75 px-3 py-2.5 text-xs"
                  >
                    <span className="size-2 shrink-0 rounded-full bg-[var(--ok)]" />
                    <div className="min-w-0 flex-1">
                      <div className="truncate font-medium text-foreground">
                        {p.label || p.hostname || p.node_ip}{' '}
                        <span className="font-mono text-[11px] font-normal text-muted-foreground">
                          ({p.node_ip})
                        </span>
                      </div>
                      <div className="truncate font-mono text-[11px] text-muted-foreground">
                        {p.base_url} · {p.sessions} 会话 · {formatRelTime(p.last_seen)}
                      </div>
                    </div>
                    <button
                      type="button"
                      onClick={() => void handleRemovePeer(p.node_ip)}
                      aria-label="移除节点"
                      title="移除节点"
                      className="flex size-7 shrink-0 items-center justify-center rounded-full text-muted-foreground transition-colors hover:bg-[var(--bad-bg)] hover:text-[var(--bad)] cursor-pointer"
                    >
                      <Trash2 className="size-3.5" />
                    </button>
                  </div>
                ))}
                {peers.length === 0 && (
                  <div className="rounded-[12px] border border-dashed border-border/75 py-7 text-center text-xs text-muted-foreground">
                    当前仅连接主节点；可使用上方命令或表单加入更多主机
                  </div>
                )}
              </div>
            </div>
          )}

          {tab === 'tunnels' && (
            <div className="flex flex-col gap-4">
              <form
                onSubmit={handleCreateTunnel}
                className="grid grid-cols-2 gap-2 rounded-[14px] border border-border/70 bg-muted/35 p-3 sm:grid-cols-12"
              >
                <input
                  type="number"
                  min={1}
                  max={65535}
                  value={listenPort}
                  onChange={(e) => setListenPort(e.target.value)}
                  placeholder="监听端口"
                  className="h-8 rounded-lg border border-border bg-background px-2 font-mono text-xs text-foreground placeholder:text-muted-foreground/70 outline-none focus:border-foreground/30 sm:col-span-2"
                />
                <input
                  type="text"
                  value={targetHost}
                  onChange={(e) => setTargetHost(e.target.value)}
                  placeholder="目标主机"
                  className="h-8 rounded-lg border border-border bg-background px-2 font-mono text-xs text-foreground placeholder:text-muted-foreground/70 outline-none focus:border-foreground/30 sm:col-span-3"
                />
                <input
                  type="number"
                  min={1}
                  max={65535}
                  value={targetPort}
                  onChange={(e) => setTargetPort(e.target.value)}
                  placeholder="目标端口"
                  className="h-8 rounded-lg border border-border bg-background px-2 font-mono text-xs text-foreground placeholder:text-muted-foreground/70 outline-none focus:border-foreground/30 sm:col-span-2"
                />
                <select
                  value={tunnelNode}
                  onChange={(e) => setTunnelNode(e.target.value)}
                  className="h-8 rounded-lg border border-border bg-background px-2 text-xs text-foreground outline-none sm:col-span-3"
                >
                  <option value="">主节点</option>
                  {nodes.map((n) => (
                    <option key={n.node_ip} value={n.node_ip}>
                      {appStore.nodeLabel(n.node_ip)} ({n.node_ip})
                    </option>
                  ))}
                </select>
                <button
                  type="submit"
                  disabled={busy}
                  className="col-span-2 inline-flex h-8 items-center justify-center gap-1 rounded-full bg-primary px-3 text-xs font-medium text-primary-foreground transition-opacity hover:opacity-90 disabled:opacity-45 cursor-pointer sm:col-span-2"
                >
                  <Plus className="size-3.5" />
                  <span>创建</span>
                </button>
              </form>

              <div className="flex items-center justify-between text-xs text-muted-foreground">
                <span>活跃端口转发 ({tunnels.length})</span>
                <button
                  type="button"
                  onClick={() => void loadTunnels()}
                  className="inline-flex items-center gap-1 text-[11px] text-muted-foreground transition-colors hover:text-foreground cursor-pointer"
                >
                  <RefreshCw className="size-3" />
                  <span>刷新流量</span>
                </button>
              </div>

              <div className="overflow-x-auto rounded-[12px] border border-border/70 bg-card/75">
                <table className="w-full text-xs">
                  <thead className="border-b border-border/70 bg-muted/35 text-[11px] text-muted-foreground">
                    <tr>
                      <th className="px-3 py-2 text-left font-medium">状态</th>
                      <th className="px-3 py-2 text-left font-medium">转发规则</th>
                      <th className="px-3 py-2 text-left font-medium">节点</th>
                      <th className="px-3 py-2 text-right font-medium">流量 (TX / RX)</th>
                      <th className="px-2 py-2" />
                    </tr>
                  </thead>
                  <tbody className="divide-y divide-border/60">
                    {tunnels.map((t) => (
                      <tr key={t.id} className="transition-colors hover:bg-accent/50">
                        <td className="px-3 py-2">
                          <span
                            className={cn(
                              'inline-flex rounded-full px-2 py-0.5 text-[10px] font-medium',
                              t.active
                                ? 'bg-[var(--ok-bg)] text-[var(--ok)]'
                                : 'bg-muted text-muted-foreground',
                            )}
                          >
                            {t.active ? '运行中' : '已停'}
                          </span>
                        </td>
                        <td className="px-3 py-2 font-mono text-foreground">
                          :{t.listen_port} → {t.target_host}:{t.target_port}
                        </td>
                        <td className="px-3 py-2 font-mono text-muted-foreground">{t.node_ip}</td>
                        <td className="px-3 py-2 text-right font-mono text-[11px] text-muted-foreground tabular-nums">
                          ↑{formatBytes(t.bytes_tx)} / ↓{formatBytes(t.bytes_rx)}
                        </td>
                        <td className="px-2 py-2 text-right">
                          <button
                            type="button"
                            onClick={() => void handleDeleteTunnel(t.id)}
                            aria-label="删除隧道"
                            title="删除隧道"
                            className="inline-flex size-6 items-center justify-center rounded-full text-muted-foreground transition-colors hover:bg-[var(--bad-bg)] hover:text-[var(--bad)] cursor-pointer"
                          >
                            <Trash2 className="size-3.5" />
                          </button>
                        </td>
                      </tr>
                    ))}
                    {tunnels.length === 0 && (
                      <tr>
                        <td colSpan={5} className="px-3 py-7 text-center text-muted-foreground">
                          暂无端口转发规则
                        </td>
                      </tr>
                    )}
                  </tbody>
                </table>
              </div>
            </div>
          )}

          {tab === 'relay' && <HostRelayTab />}
          {tab === 'notify' && <HostNotifyTab />}
        </div>
      </div>
    </div>
  )
}
