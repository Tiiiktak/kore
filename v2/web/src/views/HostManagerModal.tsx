import { useCallback, useEffect, useState, type FormEvent } from 'react'
import { ArrowRightLeft, Bell, Copy, Globe, Plus, RefreshCw, Server, Trash2, X } from 'lucide-react'
import { toast } from 'sonner'
import { apiGet, apiPost } from '@/core/api'
import { appStore, useAppStore } from '@/core/store'
import type { TunnelInfo } from '@/core/types'
import { HostNotifyTab } from '@/views/HostNotifyTab'
import { HostRelayTab } from '@/views/HostRelayTab'
import { copyText, errMsg, formatBytes, formatRelTime } from '@/views/viewUtils'

type TabId = 'peers' | 'tunnels' | 'relay' | 'notify'
interface PeerRow { node_ip: string; hostname: string; label: string; base_url: string; sessions: number; last_seen: number }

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
    } catch (e) { toast.error(errMsg(e)) }
  }, [])

  const loadTunnels = useCallback(async () => {
    try {
      const res = await apiGet<{ ok: boolean; tunnels?: TunnelInfo[] }>('/api/v2/tunnels')
      if (res.ok) setTunnels(res.tunnels ?? [])
    } catch (e) { toast.error(errMsg(e)) }
  }, [])

  useEffect(() => {
    if (!open) return
    if (tab === 'peers') void loadPeers()
    if (tab === 'tunnels') void loadTunnels()
  }, [open, tab, loadPeers, loadTunnels])

  useEffect(() => {
    if (!open) return
    const onKey = (e: KeyboardEvent) => { if (e.key === 'Escape') onClose() }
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
        action: 'add', url: peerUrl.trim(), label: peerLabel.trim() || undefined, token: peerToken.trim() || undefined,
      })
      if (!res.ok) throw new Error(res.error || '添加节点失败')
      toast.success('节点已添加')
      setPeerUrl(''); setPeerLabel(''); setPeerToken('')
      await Promise.all([loadPeers(), appStore.refreshRoster()])
    } catch (e) { toast.error(errMsg(e)) } finally { setBusy(false) }
  }

  async function handleRemovePeer(nodeIp: string) {
    try {
      const res = await apiPost<{ ok: boolean; error?: string }>('/api/v2/peers', { action: 'remove', node_ip: nodeIp })
      if (!res.ok) throw new Error(res.error || '移除节点失败')
      toast.success(`已移除节点 ${nodeIp}`)
      await Promise.all([loadPeers(), appStore.refreshRoster()])
    } catch (e) { toast.error(errMsg(e)) }
  }

  async function handleCreateTunnel(e: FormEvent) {
    e.preventDefault()
    const lp = Number(listenPort), tp = Number(targetPort)
    if (!lp || !tp) { toast.error('请填写有效的监听端口和目标端口'); return }
    setBusy(true)
    try {
      const res = await apiPost<{ ok: boolean; tunnels?: TunnelInfo[]; error?: string }>('/api/v2/tunnels', {
        action: 'create', listen_port: lp, target_host: targetHost.trim() || '127.0.0.1', target_port: tp, node_ip: tunnelNode || undefined,
      })
      if (!res.ok) throw new Error(res.error || '创建隧道失败')
      toast.success(`隧道 :${lp} → ${targetHost}:${tp} 已开启`)
      setListenPort(''); setTargetPort('')
      setTunnels(res.tunnels ?? [])
    } catch (e) { toast.error(errMsg(e)) } finally { setBusy(false) }
  }

  async function handleDeleteTunnel(id: string) {
    try {
      const res = await apiPost<{ ok: boolean; tunnels?: TunnelInfo[]; error?: string }>('/api/v2/tunnels', { action: 'delete', id })
      if (!res.ok) throw new Error(res.error || '删除隧道失败')
      toast.success('端口转发已关闭')
      setTunnels(res.tunnels ?? tunnels.filter((t) => t.id !== id))
    } catch (e) { toast.error(errMsg(e)) }
  }

  const tabs: Array<{ id: TabId; label: string; icon: typeof Server }> = [
    { id: 'peers', label: '节点与接入', icon: Server },
    { id: 'tunnels', label: '端口转发', icon: ArrowRightLeft },
    { id: 'relay', label: '远程 Relay & 配对', icon: Globe },
    { id: 'notify', label: '消息通知', icon: Bell },
  ]

  return (
    <div className="fixed inset-0 z-50 bg-black/60 backdrop-blur-xs flex items-center justify-center p-3 sm:p-4" onMouseDown={(e) => e.target === e.currentTarget && onClose()}>
      <div className="w-full max-w-2xl max-h-[88dvh] rounded-2xl border border-[var(--border)] bg-[var(--bg-elevated)] text-[var(--text)] shadow-2xl flex flex-col overflow-hidden">
        <div className="px-4 py-3 border-b border-[var(--border)] flex items-center justify-between">
          <div className="font-semibold text-sm">主机与网络管理</div>
          <button type="button" onClick={onClose} className="p-1.5 rounded-lg text-[var(--text-muted)] hover:text-[var(--text)] hover:bg-[var(--bg-hover)] cursor-pointer"><X className="w-4 h-4" /></button>
        </div>

        <div className="px-4 pt-2 border-b border-[var(--border)] flex items-center gap-1 overflow-x-auto">
          {tabs.map((t) => {
            const Icon = t.icon
            return (
              <button
                key={t.id}
                type="button"
                onClick={() => setTab(t.id)}
                className={`px-3 py-2 text-xs font-medium border-b-2 flex items-center gap-1.5 shrink-0 transition cursor-pointer ${
                  tab === t.id ? 'border-[var(--brand)] text-[var(--text)]' : 'border-transparent text-[var(--text-muted)] hover:text-[var(--text)]'
                }`}
              >
                <Icon className="w-3.5 h-3.5" /> <span>{t.label}</span>
              </button>
            )
          })}
        </div>

        <div className="flex-1 overflow-y-auto p-4">
          {tab === 'peers' && (
            <div className="space-y-4">
              {joinCmd && (
                <div className="rounded-xl border border-[var(--border)] bg-[var(--bg-canvas)] p-3 space-y-1.5">
                  <div className="flex items-center justify-between text-xs">
                    <span className="font-medium">快速接入新主机 (--join)</span>
                    <button type="button" onClick={() => void copyText(joinCmd, '接入命令已复制')} className="text-[var(--brand)] hover:underline flex items-center gap-1 cursor-pointer">
                      <Copy className="w-3 h-3" /> 复制命令
                    </button>
                  </div>
                  <code className="block text-[11px] font-mono bg-[var(--bg-elevated)] rounded-lg px-2.5 py-2 break-all text-[var(--text-muted)]">{joinCmd}</code>
                </div>
              )}

              <form onSubmit={handleAddPeer} className="grid grid-cols-1 sm:grid-cols-12 gap-2">
                <input type="text" value={peerUrl} onChange={(e) => setPeerUrl(e.target.value)} placeholder="http://10.0.0.2:8198" className="sm:col-span-5 h-8 rounded-lg border border-[var(--border)] bg-[var(--bg-canvas)] px-2.5 text-xs font-mono outline-none focus:border-[var(--brand)]" />
                <input type="text" value={peerLabel} onChange={(e) => setPeerLabel(e.target.value)} placeholder="节点备注名" className="sm:col-span-3 h-8 rounded-lg border border-[var(--border)] bg-[var(--bg-canvas)] px-2.5 text-xs outline-none" />
                <input type="password" value={peerToken} onChange={(e) => setPeerToken(e.target.value)} placeholder="Token (可选)" className="sm:col-span-2 h-8 rounded-lg border border-[var(--border)] bg-[var(--bg-canvas)] px-2 text-xs font-mono outline-none" />
                <button type="submit" disabled={busy || !peerUrl.trim()} className="sm:col-span-2 h-8 rounded-lg bg-[var(--brand)] text-white text-xs font-medium flex items-center justify-center gap-1 cursor-pointer">
                  <Plus className="w-3.5 h-3.5" /> 添加
                </button>
              </form>

              <div className="space-y-1.5">
                {peers.map((p) => (
                  <div key={p.node_ip} className="flex items-center gap-3 rounded-xl border border-[var(--border)] bg-[var(--bg-canvas)] px-3 py-2.5 text-xs">
                    <div className="min-w-0 flex-1">
                      <div className="font-medium truncate">
                        {p.label || p.hostname || p.node_ip} <span className="font-mono text-[11px] text-[var(--text-muted)]">({p.node_ip})</span>
                      </div>
                      <div className="text-[11px] text-[var(--text-muted)] font-mono truncate">{p.base_url} · {p.sessions} 会话 · {formatRelTime(p.last_seen)}</div>
                    </div>
                    <button type="button" onClick={() => void handleRemovePeer(p.node_ip)} className="p-1.5 rounded-lg text-[var(--text-muted)] hover:text-[var(--bad)] hover:bg-[var(--bg-hover)] cursor-pointer" title="移除节点">
                      <Trash2 className="w-3.5 h-3.5" />
                    </button>
                  </div>
                ))}
                {peers.length === 0 && (
                  <div className="text-xs text-[var(--text-muted)] text-center py-5 border border-dashed border-[var(--border)] rounded-xl">
                    当前仅连接主节点；可使用上方命令或表单加入更多主机
                  </div>
                )}
              </div>
            </div>
          )}

          {tab === 'tunnels' && (
            <div className="space-y-4">
              <form onSubmit={handleCreateTunnel} className="grid grid-cols-2 sm:grid-cols-12 gap-2">
                <input type="number" min={1} max={65535} value={listenPort} onChange={(e) => setListenPort(e.target.value)} placeholder="监听端口" className="sm:col-span-2 h-8 rounded-lg border border-[var(--border)] bg-[var(--bg-canvas)] px-2 text-xs font-mono outline-none focus:border-[var(--brand)]" />
                <input type="text" value={targetHost} onChange={(e) => setTargetHost(e.target.value)} placeholder="目标主机" className="sm:col-span-3 h-8 rounded-lg border border-[var(--border)] bg-[var(--bg-canvas)] px-2 text-xs font-mono outline-none" />
                <input type="number" min={1} max={65535} value={targetPort} onChange={(e) => setTargetPort(e.target.value)} placeholder="目标端口" className="sm:col-span-2 h-8 rounded-lg border border-[var(--border)] bg-[var(--bg-canvas)] px-2 text-xs font-mono outline-none focus:border-[var(--brand)]" />
                <select value={tunnelNode} onChange={(e) => setTunnelNode(e.target.value)} className="sm:col-span-3 h-8 rounded-lg border border-[var(--border)] bg-[var(--bg-canvas)] px-2 text-xs outline-none">
                  <option value="">主节点</option>
                  {nodes.map((n) => <option key={n.node_ip} value={n.node_ip}>{appStore.nodeLabel(n.node_ip)} ({n.node_ip})</option>)}
                </select>
                <button type="submit" disabled={busy} className="col-span-2 sm:col-span-2 h-8 rounded-lg bg-[var(--brand)] text-white text-xs font-medium flex items-center justify-center gap-1 cursor-pointer">
                  <Plus className="w-3.5 h-3.5" /> 创建
                </button>
              </form>

              <div className="flex items-center justify-between text-[11px] text-[var(--text-muted)]">
                <span>活跃端口转发 ({tunnels.length})</span>
                <button type="button" onClick={() => void loadTunnels()} className="flex items-center gap-1 hover:text-[var(--text)] cursor-pointer"><RefreshCw className="w-3 h-3" /> 刷新流量</button>
              </div>

              <div className="rounded-xl border border-[var(--border)] overflow-x-auto">
                <table className="w-full text-xs">
                  <thead className="bg-[var(--bg-canvas)] text-[11px] text-[var(--text-muted)] border-b border-[var(--border)]">
                    <tr>
                      <th className="text-left px-3 py-2 font-medium">状态</th>
                      <th className="text-left px-3 py-2 font-medium">转发规则</th>
                      <th className="text-left px-3 py-2 font-medium">节点</th>
                      <th className="text-right px-3 py-2 font-medium">流量 (TX / RX)</th>
                      <th className="px-2 py-2" />
                    </tr>
                  </thead>
                  <tbody className="divide-y divide-[var(--border)]">
                    {tunnels.map((t) => (
                      <tr key={t.id} className="hover:bg-[var(--bg-hover)]">
                        <td className="px-3 py-2">
                          <span className={`inline-flex text-[10px] px-1.5 py-0.5 rounded-full ${t.active ? 'bg-[var(--ok)]/15 text-[var(--ok)]' : 'bg-[var(--bg-canvas)] text-[var(--text-muted)]'}`}>
                            {t.active ? '运行中' : '已停'}
                          </span>
                        </td>
                        <td className="px-3 py-2 font-mono">:{t.listen_port} → {t.target_host}:{t.target_port}</td>
                        <td className="px-3 py-2 text-[var(--text-muted)] font-mono">{t.node_ip}</td>
                        <td className="px-3 py-2 text-right font-mono text-[11px] text-[var(--text-muted)]">↑{formatBytes(t.bytes_tx)} / ↓{formatBytes(t.bytes_rx)}</td>
                        <td className="px-2 py-2 text-right">
                          <button type="button" onClick={() => void handleDeleteTunnel(t.id)} className="p-1 text-[var(--text-muted)] hover:text-[var(--bad)] cursor-pointer" title="删除隧道">
                            <Trash2 className="w-3.5 h-3.5" />
                          </button>
                        </td>
                      </tr>
                    ))}
                    {tunnels.length === 0 && <tr><td colSpan={5} className="px-3 py-6 text-center text-[var(--text-muted)]">暂无端口转发规则</td></tr>}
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
