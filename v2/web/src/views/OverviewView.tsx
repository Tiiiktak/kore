import { useEffect, useState } from 'react'
import { Activity, Cpu, FolderOpen, HardDrive, MemoryStick, Plus, RefreshCw, Server, Terminal, Zap } from 'lucide-react'
import { AgentIcon } from '@/components/icons/AgentIcon'
import { appStore, useAppStore } from '@/core/store'
import type { HostNode, NodeMetrics, SessionBlock, SessionState } from '@/core/types'
import { formatGbFromKb } from '@/views/viewUtils'

const STATE_META: Record<SessionState, { label: string; color: string }> = {
  busy: { label: '运行中', color: 'var(--info)' },
  waiting: { label: '等待确认', color: 'var(--warn)' },
  done: { label: '已完成', color: 'var(--ok)' },
  idle: { label: '空闲', color: 'var(--text-muted)' },
  dormant: { label: '休眠', color: 'var(--text-muted)' },
  exited: { label: '已退出', color: 'var(--bad)' },
}

function MeterBar({ pct, brand }: { pct: number; brand?: boolean }) {
  const w = Math.max(0, Math.min(100, Number.isFinite(pct) ? pct : 0))
  const bg = brand ? 'var(--brand)' : w >= 88 ? 'var(--bad)' : w >= 70 ? 'var(--warn)' : 'var(--ok)'
  return (
    <div className="h-1.5 w-full rounded-full bg-[var(--bg-canvas)] overflow-hidden">
      <div className="h-full rounded-full transition-all duration-300" style={{ width: `${w}%`, backgroundColor: bg }} />
    </div>
  )
}

function NodeCard({ node, metrics, online, sessionCount }: { node: HostNode; metrics?: NodeMetrics; online: boolean; sessionCount: number }) {
  const [spawning, setSpawning] = useState(false)
  const label = appStore.nodeLabel(node.node_ip)
  const cpus = metrics?.cpus || 0
  const load1 = metrics?.load1 ?? 0
  const cpuPct = cpus > 0 ? Math.min(100, (load1 / cpus) * 100) : 0
  const memTotal = metrics?.mem_total_kb || 0
  const memUsed = Math.max(0, memTotal - (metrics?.mem_avail_kb || 0))
  const diskTotal = metrics?.disk_total_kb || 0
  const diskUsed = metrics?.disk_used_kb || 0
  const gpus = metrics?.gpus ?? []

  async function handleNewTerm() {
    setSpawning(true)
    try {
      await appStore.launchTerminal({ node_ip: node.node_ip })
      appStore.setMainView('workspace')
      appStore.setMobileTab('stage')
    } finally { setSpawning(false) }
  }

  return (
    <div className="rounded-xl border border-[var(--border)] bg-[var(--bg-elevated)] p-4 flex flex-col gap-3 hover:border-[var(--brand)]/40 transition-colors">
      <div className="flex items-start justify-between gap-2">
        <div className="min-w-0">
          <div className="flex items-center gap-2">
            <span className="w-2 h-2 rounded-full shrink-0" style={{ backgroundColor: online ? 'var(--ok)' : 'var(--bad)' }} />
            <span className="font-semibold text-sm truncate">{label}</span>
            {node.self && <span className="text-[10px] px-1.5 py-0.5 rounded bg-[var(--brand)]/15 text-[var(--brand)] font-medium">本机</span>}
          </div>
          <div className="text-[11px] text-[var(--text-muted)] font-mono mt-0.5 truncate">
            {node.node_ip}{node.hostname && node.hostname !== label ? ` · ${node.hostname}` : ''}{metrics?.kore_version ? ` · v${metrics.kore_version}` : ''}
          </div>
        </div>
        <span className="text-[11px] px-2 py-0.5 rounded-full border border-[var(--border)] bg-[var(--bg-canvas)] text-[var(--text-muted)] shrink-0">
          {sessionCount} 会话
        </span>
      </div>

      <div className="space-y-2 text-[11px]">
        <div>
          <div className="flex justify-between mb-1">
            <span className="flex items-center gap-1.5 text-[var(--text-muted)]"><Cpu className="w-3.5 h-3.5" /> CPU</span>
            <span className="font-mono">{cpus ? `${cpus}C · Load ${load1.toFixed(2)}` : '—'}</span>
          </div>
          <MeterBar pct={cpuPct} />
        </div>
        <div>
          <div className="flex justify-between mb-1">
            <span className="flex items-center gap-1.5 text-[var(--text-muted)]"><MemoryStick className="w-3.5 h-3.5" /> 内存</span>
            <span className="font-mono">{memTotal ? `${formatGbFromKb(memUsed)} / ${formatGbFromKb(memTotal)} GB` : '—'}</span>
          </div>
          <MeterBar pct={memTotal > 0 ? (memUsed / memTotal) * 100 : 0} />
        </div>
        <div>
          <div className="flex justify-between mb-1">
            <span className="flex items-center gap-1.5 text-[var(--text-muted)]"><HardDrive className="w-3.5 h-3.5" /> 磁盘</span>
            <span className="font-mono">{diskTotal ? `${formatGbFromKb(diskUsed)} / ${formatGbFromKb(diskTotal)} GB` : '—'}</span>
          </div>
          <MeterBar pct={diskTotal > 0 ? (diskUsed / diskTotal) * 100 : 0} />
        </div>
      </div>

      {gpus.length > 0 && (
        <div className="pt-1.5 border-t border-[var(--border)] space-y-1.5">
          <div className="flex items-center gap-1 text-[11px] text-[var(--text-muted)]">
            <Zap className="w-3 h-3 text-[var(--brand)]" /> GPU ({gpus.length})
          </div>
          <div className="grid grid-cols-1 sm:grid-cols-2 gap-1.5">
            {gpus.map((g, idx) => (
              <div key={idx} className="rounded-lg bg-[var(--bg-canvas)] border border-[var(--border)] px-2.5 py-1.5 text-[11px]">
                <div className="flex justify-between font-mono mb-1">
                  <span className="text-[var(--text-muted)]">GPU {idx}</span>
                  <span>{Math.round(g.util)}% · {(g.mem_used / 1024).toFixed(1)}/{(g.mem_total / 1024).toFixed(0)}G</span>
                </div>
                <MeterBar pct={Math.max(g.util, g.mem_total > 0 ? (g.mem_used / g.mem_total) * 100 : 0)} brand />
              </div>
            ))}
          </div>
        </div>
      )}

      <div className="mt-auto pt-1 flex items-center gap-2">
        <button
          type="button"
          disabled={!online || spawning}
          onClick={() => void handleNewTerm()}
          className="flex-1 h-8 rounded-lg bg-[var(--brand)] hover:brightness-110 disabled:opacity-50 text-white text-xs font-medium flex items-center justify-center gap-1.5 cursor-pointer"
        >
          <Plus className="w-3.5 h-3.5" /> 新建终端
        </button>
        <button
          type="button"
          disabled={!online}
          onClick={() => { appStore.openFiles(node.node_ip, '~'); appStore.setMainView('workspace'); appStore.setMobileTab('stage') }}
          className="flex-1 h-8 rounded-lg border border-[var(--border)] bg-[var(--bg-canvas)] hover:bg-[var(--bg-hover)] disabled:opacity-50 text-xs font-medium flex items-center justify-center gap-1.5 cursor-pointer"
        >
          <FolderOpen className="w-3.5 h-3.5" /> 浏览文件
        </button>
      </div>
    </div>
  )
}

export function OverviewView() {
  const { roster, sysinfo } = useAppStore()
  const [refreshing, setRefreshing] = useState(false)

  useEffect(() => {
    void appStore.refreshSysinfo()
    const timer = window.setInterval(() => void appStore.refreshSysinfo(), 10_000)
    return () => window.clearInterval(timer)
  }, [])

  const nodes = roster?.nodes ?? []
  const sessions = roster?.sessions ?? []
  const unreachable = new Set(roster?.unreachable_nodes ?? [])
  const onlineCount = nodes.filter((n) => !unreachable.has(n.node_ip)).length
  const activeAgents = sessions.filter((s) => s.state === 'busy' || s.state === 'waiting').length
  const countByNode = new Map<string, number>()
  for (const s of sessions) countByNode.set(s.node_ip, (countByNode.get(s.node_ip) ?? 0) + 1)

  async function handleRefresh() {
    setRefreshing(true)
    try { await Promise.all([appStore.refreshRoster(), appStore.refreshSysinfo()]) } finally { setRefreshing(false) }
  }

  function jumpSession(s: SessionBlock) {
    appStore.openSession(s)
    appStore.setMainView('workspace')
    appStore.setMobileTab('stage')
  }

  return (
    <div className="h-full w-full overflow-y-auto bg-[var(--bg-canvas)] text-[var(--text)]">
      <div className="max-w-6xl mx-auto p-4 sm:p-6 space-y-6">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div>
            <h2 className="text-base font-semibold tracking-tight flex items-center gap-2">
              <Server className="w-4 h-4 text-[var(--brand)]" /> 集群总览
            </h2>
            <p className="text-xs text-[var(--text-muted)] mt-0.5">实时硬件监控与多主机活跃会话调度</p>
          </div>
          <div className="flex items-center gap-2 text-xs">
            <span className="px-2.5 py-1 rounded-full border border-[var(--border)] bg-[var(--bg-elevated)]">
              在线 <strong className="text-[var(--ok)]">{onlineCount}</strong>/{nodes.length}
            </span>
            <span className="px-2.5 py-1 rounded-full border border-[var(--border)] bg-[var(--bg-elevated)]">
              会话 <strong>{sessions.length}</strong>
            </span>
            {activeAgents > 0 && (
              <span className="px-2.5 py-1 rounded-full border border-[var(--brand)]/40 bg-[var(--brand)]/10 text-[var(--brand)]">
                执行/待确认 {activeAgents}
              </span>
            )}
            <button type="button" onClick={() => void handleRefresh()} className="h-8 px-2.5 rounded-lg border border-[var(--border)] bg-[var(--bg-elevated)] hover:bg-[var(--bg-hover)] flex items-center gap-1.5 cursor-pointer">
              <RefreshCw className={`w-3.5 h-3.5 ${refreshing ? 'animate-spin' : ''}`} /> 刷新
            </button>
          </div>
        </div>

        <section>
          <div className="grid grid-cols-1 md:grid-cols-2 xl:grid-cols-3 gap-4">
            {nodes.map((node) => (
              <NodeCard key={node.node_ip} node={node} metrics={sysinfo[node.node_ip]} online={!unreachable.has(node.node_ip)} sessionCount={countByNode.get(node.node_ip) ?? 0} />
            ))}
          </div>
          {nodes.length === 0 && (
            <div className="rounded-xl border border-dashed border-[var(--border)] p-8 text-center text-xs text-[var(--text-muted)]">暂无已发现主机节点</div>
          )}
        </section>

        <section className="space-y-3">
          <h3 className="text-xs font-semibold uppercase tracking-wider text-[var(--text-muted)] flex items-center gap-1.5">
            <Activity className="w-3.5 h-3.5 text-[var(--brand)]" /> 活跃终端会话 ({sessions.length})
          </h3>
          {sessions.length === 0 ? (
            <div className="rounded-xl border border-dashed border-[var(--border)] p-8 text-center space-y-2">
              <Terminal className="w-6 h-6 mx-auto text-[var(--text-muted)] opacity-60" />
              <div className="text-xs text-[var(--text-muted)]">当前没有运行中的终端会话</div>
            </div>
          ) : (
            <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-3">
              {sessions.map((s) => {
                const st = STATE_META[s.state] ?? STATE_META.idle
                return (
                  <button
                    key={`${s.node_ip}/${s.name}`}
                    type="button"
                    onClick={() => jumpSession(s)}
                    className="text-left rounded-xl border border-[var(--border)] bg-[var(--bg-elevated)] hover:border-[var(--brand)]/50 hover:bg-[var(--bg-hover)] p-3.5 transition-colors cursor-pointer space-y-1.5"
                  >
                    <div className="flex items-center gap-2">
                      <AgentIcon provider={s.provider || s.detected_provider || 'shell'} size={16} className="shrink-0" />
                      <span className="text-xs font-medium truncate flex-1">{appStore.sessionTitle(s)}</span>
                      <span className="text-[10px] px-1.5 py-0.5 rounded-full shrink-0" style={{ color: st.color, backgroundColor: `color-mix(in srgb, ${st.color} 14%, transparent)` }}>
                        {st.label}
                      </span>
                    </div>
                    <div className="text-[11px] text-[var(--text-muted)] font-mono truncate">
                      {appStore.nodeLabel(s.node_ip)} · {s.live_cwd || s.cwd || '~'}
                    </div>
                    {s.summary && <div className="text-[11px] text-[var(--text-muted)] truncate opacity-85">{s.summary}</div>}
                  </button>
                )
              })}
            </div>
          )}
        </section>
      </div>
    </div>
  )
}
