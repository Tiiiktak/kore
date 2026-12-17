// Single canonical session & cluster action helpers shared across Sidebar, Header,
// Overview, TabGroupPanel, CommandPalette, and RenameDialog.
import { toast } from 'sonner'
import {
  kFsRoots,
  kPost,
  kPtyPromote,
  kUpdateSessionTitle,
  setLabel,
  type NodeMetrics,
} from '@/lib/api'
import { paneStore } from '@/lib/pane/store'

export type NodeHealthLevel = 0 | 1 | 2

export interface NodeHealthItem {
  label: string
  value: string
  sub?: string
  level: NodeHealthLevel
}

export interface NodeHealth {
  level: NodeHealthLevel
  items: NodeHealthItem[]
  title: string
}

/** Map OSC 7501 ActivityState into Kore signal dot state (single source of truth). */
export function activityToSignal(
  actState?: string | null,
  opts?: { errorAs?: 'dead' | 'error' },
): string | undefined {
  switch (actState) {
    case 'blocked':
      return 'waiting'
    case 'error':
      return opts?.errorAs ?? 'dead'
    case 'working':
      return 'busy'
    case 'done':
      return 'done'
    default:
      return undefined
  }
}

function pctLevel(p: number): NodeHealthLevel {
  return p >= 90 ? 2 : p >= 75 ? 1 : 0
}

function loadLevel(ratio: number): NodeHealthLevel {
  return ratio >= 1.5 ? 2 : ratio >= 1 ? 1 : 0
}

/** Single canonical node resource health computation shared by Sidebar & Overview. */
export function computeNodeHealth(sys?: NodeMetrics): NodeHealth | null {
  if (!sys) return null
  const items: NodeHealthItem[] = []
  const parts: string[] = []

  if (sys.load1 != null) {
    const ratio = sys.cpus ? sys.load1 / sys.cpus : 0
    const sub = sys.cpus ? '/' + sys.cpus : undefined
    items.push({ label: '负载', value: sys.load1.toFixed(1), sub, level: loadLevel(ratio) })
    parts.push(`负载 ${sys.load1.toFixed(1)}${sub || ''}`)
  }
  if (sys.mem_total_kb) {
    const pct = Math.round((100 * (sys.mem_total_kb - (sys.mem_avail_kb ?? 0))) / sys.mem_total_kb)
    items.push({ label: '内存', value: `${pct}%`, level: pctLevel(pct) })
    parts.push(`内存 ${pct}%`)
  }
  if (sys.disk_total_kb) {
    const pct = Math.round((100 * (sys.disk_used_kb ?? 0)) / sys.disk_total_kb)
    items.push({ label: '磁盘', value: `${pct}%`, level: pctLevel(pct) })
    parts.push(`磁盘 ${pct}%`)
  }
  const gpus = sys.gpus ?? []
  if (gpus.length) {
    const avg = Math.round(gpus.reduce((a, g) => a + g.util, 0) / gpus.length)
    const sub = `×${gpus.length}`
    items.push({ label: 'GPU', value: `${avg}%`, sub, level: pctLevel(avg) })
    parts.push(`GPU ${avg}%${sub}`)
  }
  if (!items.length) return null
  const level = Math.max(...items.map((i) => i.level)) as NodeHealthLevel
  return { level, items, title: parts.join(' · ') }
}

/**
 * Single canonical session termination: ALWAYS clears Undo-Close protection first so
 * `paneStore.syncRoster` prunes the session immediately instead of keeping a dead ghost pane.
 */
export async function killSession(opts: {
  nodeIp: string
  name: string
  displayName?: string
  onDone?: () => void
}): Promise<boolean> {
  const { nodeIp, name, displayName, onDone } = opts
  try {
    paneStore.clearUndoProtected(nodeIp, name)
    await kPost('stop', { node_ip: nodeIp, name })
    toast('已结束会话', { description: displayName || name })
    if (onDone) {
      setTimeout(onDone, 1200)
    }
    return true
  } catch (e) {
    toast.error('结束失败', { description: (e as Error).message })
    return false
  }
}

/**
 * Single canonical rename for sessions and nodes:
 * - For `'session'`: updates backend session title (`kUpdateSessionTitle`) AND syncs `/api/labels`
 *   so title stays consistent across roster, sidebar, headers, and multi-device clients.
 * - For `'node'`: updates `/api/labels`.
 */
export async function renameSession(opts: {
  kind: 'node' | 'session'
  key: string
  name: string
  onDone?: () => void
}): Promise<void> {
  const trimmed = opts.name.trim()
  if (opts.kind === 'session') {
    const slash = opts.key.indexOf('/')
    if (slash > 0) {
      const nodeIp = opts.key.slice(0, slash)
      const sessName = opts.key.slice(slash + 1)
      await Promise.allSettled([
        kUpdateSessionTitle(nodeIp, sessName, trimmed, 'user'),
        setLabel('session', opts.key, trimmed),
      ]).then((results) => {
        const labelRes = results[1]
        if (labelRes.status === 'rejected') {
          throw labelRes.reason
        }
      })
    } else {
      await setLabel('session', opts.key, trimmed)
    }
  } else {
    await setLabel('node', opts.key, trimmed)
  }
  toast(trimmed ? '已改备注名' : '已清除备注名')
  opts.onDone?.()
}

/** Promote an ephemeral Native PTY terminal into a persistent sidebar-backed session. */
export async function promoteSession(opts: {
  tabId?: string
  nodeIp: string
  name: string
  label?: string
  onDone?: () => void
}): Promise<boolean> {
  try {
    await kPtyPromote(opts.nodeIp, opts.name)
    if (opts.tabId) {
      paneStore.updateTab(opts.tabId, { ephemeral: false })
    }
    toast('已固定到侧栏', { description: `${opts.label || opts.name} · 现为持久终端` })
    if (opts.onDone) {
      opts.onDone()
      setTimeout(opts.onDone, 1000)
    }
    return true
  } catch (e) {
    toast.error('固定失败', { description: (e as Error).message })
    return false
  }
}

/**
 * Single canonical "Browse Project Files" helper replacing 4 duplicated copies across
 * Sidebar, Header, TabGroupPanel, NewTabPopover, and CommandPalette.
 * Uses `kFsRoots(nodeIp)` when `cwd` is absent or relative.
 */
export async function openProjectFiles(opts: {
  nodeIp: string
  cwd?: string
  nodeName?: string
  groupId?: string
  split?: 'right' | 'down'
  asNewWorkspace?: boolean
}): Promise<boolean> {
  const { nodeIp, nodeName, groupId, split, asNewWorkspace } = opts
  if (!nodeIp) {
    toast.error('暂无可用机器')
    return false
  }
  const direct = (opts.cwd || '').trim()
  let targetPath = direct.startsWith('/') ? direct : ''
  if (!targetPath) {
    try {
      const res = await kFsRoots(nodeIp)
      targetPath = res.ok && res.roots?.length ? res.roots[0].path : '/'
    } catch {
      targetPath = '/'
    }
  }
  if (!targetPath) return false

  paneStore.setMainMode('workbench')
  const tabSpec = {
    kind: 'files' as const,
    node_ip: nodeIp,
    root: targetPath,
    path: targetPath,
    nodeName,
  }
  if (asNewWorkspace) {
    paneStore.createWorkspaceWithTab(tabSpec, { node_ip: nodeIp, cwd: targetPath })
  } else {
    paneStore.openFiles(tabSpec, { groupId, split })
  }
  return true
}

export const sessionActions = {
  activityToSignal,
  computeNodeHealth,
  killSession,
  renameSession,
  promoteSession,
  openProjectFiles,
}
