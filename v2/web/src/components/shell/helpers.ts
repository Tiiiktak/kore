import type { HostNode, SavedProject, SessionBlock, SessionState } from '@/core/types'

const RAW_BLOCK_RE = /^kore[-_](?:t[-_])?[0-9a-z]{3,}$/i

export interface SidebarGroup {
  key: string
  nodeIp: string
  cwd: string
  label: string
  sublabel?: string
  pinned: boolean
  offline?: boolean
  sessions: SessionBlock[]
}

export function basenameOf(path?: string | null): string {
  if (!path) return '~'
  const trimmed = path.replace(/\/+$/, '')
  if (!trimmed || trimmed === '/') return trimmed || '~'
  const idx = trimmed.lastIndexOf('/')
  return idx >= 0 ? trimmed.slice(idx + 1) || '/' : trimmed
}

export function shortCwd(path?: string | null): string {
  if (!path) return '~'
  const homeMatch = path.match(/^\/(?:home|Users)\/[^/]+(\/.*)?$/)
  if (homeMatch) return `~${homeMatch[1] || ''}`
  if (path === '/root' || path.startsWith('/root/')) return `~${path.slice(5)}`
  const parts = path.split('/').filter(Boolean)
  return parts.length <= 3 ? path : `…/${parts.slice(-2).join('/')}`
}

export function sessionProvider(s?: SessionBlock | null): string | undefined {
  if (!s) return undefined
  return s.provider || s.detected_provider || s.fg_process || s.command || undefined
}

export function humanSessionTitle(s: SessionBlock, storeTitle?: string): string {
  const candidates = [s.generated_title, s.first_prompt, s.title, storeTitle, basenameOf(s.live_cwd || s.cwd)]
  for (const raw of candidates) {
    const t = (raw ?? '').replace(/\s+/g, ' ').trim()
    if (t && !RAW_BLOCK_RE.test(t)) return t.length > 64 ? `${t.slice(0, 63)}…` : t
  }
  return basenameOf(s.live_cwd || s.cwd) || 'Terminal'
}

export function statusDotClass(state?: SessionState, dormant?: boolean): string {
  if (dormant || state === 'dormant') return 'border border-[var(--text-muted)]/60 bg-transparent'
  switch (state) {
    case 'busy':
      return 'bg-[var(--brand)] shadow-[0_0_6px_var(--brand)] animate-pulse'
    case 'waiting':
      return 'bg-[var(--warn)] shadow-[0_0_6px_var(--warn)] animate-pulse'
    case 'done':
      return 'bg-[var(--ok)]'
    case 'exited':
      return 'bg-[var(--bad)]/80'
    default:
      return 'bg-[var(--text-muted)]/45'
  }
}

export function statusLabel(state?: SessionState, dormant?: boolean): string {
  if (dormant || state === 'dormant') return '休眠'
  switch (state) {
    case 'busy':
      return '运行中'
    case 'waiting':
      return '等待输入'
    case 'done':
      return '已完成'
    case 'exited':
      return '已退出'
    default:
      return '空闲'
  }
}

export function fuzzyScore(query: string, text: string): number {
  if (!query) return 1
  const q = query.toLowerCase()
  const t = text.toLowerCase()
  const idx = t.indexOf(q)
  if (idx >= 0) return idx === 0 ? 100 : 70 - Math.min(idx, 40)
  let qi = 0
  for (let i = 0; i < t.length && qi < q.length; i++) {
    if (t[i] === q[qi]) qi++
  }
  return qi === q.length ? q.length * 4 : 0
}

export function buildSidebarGroups(opts: {
  groupBy: 'project' | 'node'
  sessions: SessionBlock[]
  nodes: HostNode[]
  savedProjects: SavedProject[]
  unreachable: Set<string>
  nodeFilter: string | null
  query: string
  nodeLabel: (ip: string) => string
}): SidebarGroup[] {
  const { groupBy, sessions, nodes, savedProjects, unreachable, nodeFilter, nodeLabel } = opts
  const q = opts.query.trim().toLowerCase()
  const multiHost = nodes.length > 1

  if (groupBy === 'node') {
    const byNode = new Map<string, SidebarGroup>()
    for (const n of nodes) {
      if (nodeFilter && n.node_ip !== nodeFilter) continue
      byNode.set(n.node_ip, {
        key: `node:${n.node_ip}`,
        nodeIp: n.node_ip,
        cwd: '~',
        label: nodeLabel(n.node_ip),
        sublabel: n.node_ip,
        pinned: Boolean(n.self),
        offline: unreachable.has(n.node_ip),
        sessions: [],
      })
    }
    for (const s of sessions) {
      let g = byNode.get(s.node_ip)
      if (!g) {
        g = {
          key: `node:${s.node_ip}`,
          nodeIp: s.node_ip,
          cwd: '~',
          label: nodeLabel(s.node_ip),
          sublabel: s.node_ip,
          pinned: false,
          offline: unreachable.has(s.node_ip),
          sessions: [],
        }
        byNode.set(s.node_ip, g)
      }
      g.sessions.push(s)
    }
    return Array.from(byNode.values()).filter((g) => !q || g.sessions.length > 0)
  }

  const savedMap = new Map(savedProjects.map((sp) => [`${sp.node_ip}::${sp.cwd}`, sp]))
  const byProj = new Map<string, SidebarGroup>()
  for (const sp of savedProjects) {
    if (!sp.pinned || (nodeFilter && sp.node_ip !== nodeFilter)) continue
    const label = sp.alias || basenameOf(sp.cwd)
    if (q && !label.toLowerCase().includes(q) && !sp.cwd.toLowerCase().includes(q)) continue
    byProj.set(`${sp.node_ip}::${sp.cwd}`, {
      key: `${sp.node_ip}::${sp.cwd}`,
      nodeIp: sp.node_ip,
      cwd: sp.cwd,
      label,
      sublabel: multiHost ? nodeLabel(sp.node_ip) : shortCwd(sp.cwd),
      pinned: true,
      sessions: [],
    })
  }
  for (const s of sessions) {
    const dir = s.cwd || s.live_cwd || '~'
    const k = `${s.node_ip}::${dir}`
    let g = byProj.get(k)
    if (!g) {
      const sp = savedMap.get(k)
      g = {
        key: k,
        nodeIp: s.node_ip,
        cwd: dir,
        label: sp?.alias || basenameOf(dir),
        sublabel: multiHost ? nodeLabel(s.node_ip) : shortCwd(dir),
        pinned: Boolean(sp?.pinned),
        sessions: [],
      }
      byProj.set(k, g)
    }
    g.sessions.push(s)
  }
  return Array.from(byProj.values()).sort((a, b) => {
    if (a.pinned !== b.pinned) return a.pinned ? -1 : 1
    if ((a.sessions.length > 0) !== (b.sessions.length > 0)) return a.sessions.length > 0 ? -1 : 1
    return a.label.localeCompare(b.label)
  })
}
