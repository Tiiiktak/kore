import { translate, type ResolvedLanguage } from '@/core/i18n'
import { getActiveLanguage } from '@/core/useI18n'
import type {
  ActivityRecord,
  HostNode,
  SavedProject,
  SessionBlock,
  SessionState,
  WsConnState,
} from '@/core/types'

const RAW_BLOCK_RE = /^kore[-_](?:t[-_])?[0-9a-z]{3,}$/i

const NODE_COLORS = [
  '#3b82f6',
  '#10b981',
  '#f59e0b',
  '#8b5cf6',
  '#ec4899',
  '#06b6d4',
  '#f97316',
]

export interface SidebarGroup {
  key: string
  nodeIp: string
  cwd: string
  label: string
  sublabel?: string
  nodeColor?: string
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

export function nodeDotColor(ip: string, idx?: number): string {
  if (typeof idx === 'number' && idx >= 0) return NODE_COLORS[idx % NODE_COLORS.length]
  let h = 0
  for (let i = 0; i < ip.length; i++) h = (h * 31 + ip.charCodeAt(i)) | 0
  return NODE_COLORS[Math.abs(h) % NODE_COLORS.length]
}

export function sessionProvider(s?: SessionBlock | null): string | undefined {
  if (!s) return undefined
  return s.detected_provider || s.provider || s.fg_process || s.command || undefined
}

export function providerDisplayLabel(provider?: string | null): string {
  const raw = (provider || '').trim().toLowerCase()
  if (!raw || raw === 'shell' || raw === 'bash' || raw === 'zsh' || raw === 'fish' || raw === 'sh') {
    return 'Shell'
  }
  if (raw === 'acp' || raw.includes('acp')) return 'ACP Bridge'
  if (raw.includes('claude')) return 'Claude'
  if (raw.includes('codex')) return 'Codex'
  if (raw.includes('gemini')) return 'Gemini'
  if (raw.includes('antigravity') || raw === 'agy') return 'Antigravity'
  if (raw.includes('opencode')) return 'OpenCode'
  if (raw.includes('goose')) return 'Goose'
  if (raw.includes('aider')) return 'Aider'
  if (raw.includes('cursor')) return 'Cursor'
  return raw.charAt(0).toUpperCase() + raw.slice(1)
}

export function humanSessionTitle(s: SessionBlock, storeTitle?: string): string {
  const candidates = [s.generated_title, s.first_prompt, s.title, storeTitle, basenameOf(s.live_cwd || s.cwd)]
  for (const raw of candidates) {
    const t = (raw ?? '').replace(/\s+/g, ' ').trim()
    if (t && !RAW_BLOCK_RE.test(t)) return t.length > 64 ? `${t.slice(0, 63)}…` : t
  }
  return basenameOf(s.live_cwd || s.cwd) || 'Terminal'
}

export function effectiveSessionState(session?: SessionBlock | null, activity?: ActivityRecord): string {
  if (activity) {
    if (activity.state === 'blocked') return 'waiting'
    if (activity.state === 'error') return 'error'
    if (activity.state === 'working') return 'busy'
    if (activity.state === 'done') return 'done'
  }
  if (!session) return 'idle'
  if (session.dormant || session.state === 'dormant') return 'dormant'
  if (session.state === 'exited') return 'dead'
  return session.state || 'idle'
}

export function statusDotClass(state?: SessionState | string, dormant?: boolean): string {
  if (dormant || state === 'dormant') return 'border border-[var(--st-dormant)] bg-transparent'
  switch (state) {
    case 'busy':
      return 'bg-[var(--st-busy)] kore-pulse'
    case 'waiting':
      return 'bg-[var(--st-waiting)] kore-blink'
    case 'done':
      return 'bg-[var(--st-done)]'
    case 'exited':
    case 'dead':
    case 'error':
      return 'bg-[var(--st-dead)]'
    default:
      return 'bg-[var(--st-idle)]'
  }
}

export function statusLabel(
  state?: SessionState | string,
  dormant?: boolean,
  lang?: ResolvedLanguage,
): string {
  const l = lang ?? getActiveLanguage()
  if (dormant || state === 'dormant') return translate(l, 'status.dormant')
  switch (state) {
    case 'busy':
      return translate(l, 'status.busy')
    case 'waiting':
      return translate(l, 'status.waiting')
    case 'done':
      return translate(l, 'status.done')
    case 'exited':
    case 'dead':
      return translate(l, 'status.exited')
    case 'error':
      return translate(l, 'status.error')
    default:
      return translate(l, 'status.idle')
  }
}

export function wsHealthMeta(
  wsState: WsConnState,
  rttMs: number | null,
  version?: string,
  lang?: ResolvedLanguage,
): { dotClass: string; label: string; title: string } {
  const l = lang ?? getActiveLanguage()
  const fullVer = version ? (version.startsWith('v') ? version : `v${version}`) : 'v2.1'
  const shortVer = fullVer.replace(/^v(\d+\.\d+).*$/, 'v$1')
  const rttStr = rttMs != null ? `${Math.round(rttMs)}ms` : ''
  if (wsState === 'open') {
    return {
      dotClass: 'bg-[var(--ok)]',
      label: rttStr ? `${shortVer} · ${rttStr}` : shortVer,
      title: `${translate(l, 'status.connectedTitle', { version: fullVer })}${rttStr ? ` · RTT ${rttStr}` : ''}`,
    }
  }
  if (wsState === 'connecting' || wsState === 'reconnecting') {
    return {
      dotClass: 'bg-[var(--warn)] kore-blink',
      label: `${shortVer} · ${translate(l, 'status.reconnectingLabel')}`,
      title: translate(l, 'status.connectingTitle', { state: wsState }),
    }
  }
  return {
    dotClass: 'bg-[var(--bad)]',
    label: `${shortVer} · ${translate(l, 'status.offlineLabel')}`,
    title: translate(l, 'status.offlineTitle'),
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
  const nodeColorMap = new Map<string, string>()
  nodes.forEach((n, idx) => nodeColorMap.set(n.node_ip, nodeDotColor(n.node_ip, idx)))
  const colorOf = (ip: string) => nodeColorMap.get(ip) ?? nodeDotColor(ip)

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
        nodeColor: colorOf(n.node_ip),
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
          nodeColor: colorOf(s.node_ip),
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
      sublabel: multiHost ? nodeLabel(sp.node_ip) : undefined,
      nodeColor: colorOf(sp.node_ip),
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
        sublabel: multiHost ? nodeLabel(s.node_ip) : undefined,
        nodeColor: colorOf(s.node_ip),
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
