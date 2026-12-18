import type {
  ActivityRecord,
  PaneTab,
  RosterData,
  SessionBlock,
  Workspace,
} from './types'
import {
  balanceSplitTree,
  basenamePath,
  collectPaneIds,
  playNotificationChime,
  removePaneFromTree,
  sessionKey,
  splitPaneInTree,
  uid,
  updateSplitRatioInTree,
} from './utils'

export interface NavEntry {
  mainView: 'workspace' | 'overview'
  workspaceId: string | null
  paneId: string | null
}

export class NavStack {
  private items: NavEntry[] = []
  private idx = -1

  push(mainView: 'workspace' | 'overview', workspaceId: string | null, paneId: string | null): void {
    const cur = this.items[this.idx]
    if (cur && cur.mainView === mainView && cur.workspaceId === workspaceId && cur.paneId === paneId) return
    this.items.splice(this.idx + 1)
    this.items.push({ mainView, workspaceId, paneId })
    if (this.items.length > 50) this.items.shift()
    this.idx = this.items.length - 1
  }

  step(delta: -1 | 1): NavEntry | null {
    const next = this.idx + delta
    if (next < 0 || next >= this.items.length) return null
    this.idx = next
    return this.items[next]
  }

  canBack(): boolean { return this.idx > 0 }
  canForward(): boolean { return this.idx >= 0 && this.idx < this.items.length - 1 }
}

/** Ingest `?token=` / `?server=` from URL and strip them immediately via replaceState. */
export function consumeUrlAuthParams(): { token: string; server: string } {
  if (typeof window === 'undefined' || !window.location) return { token: '', server: '' }
  const sp = new URLSearchParams(window.location.search)
  const token = (sp.get('token') || '').trim()
  const server = (sp.get('server') || '').trim()
  if (token || server) {
    sp.delete('token')
    sp.delete('server')
    const rest = sp.toString()
    const clean = `${window.location.pathname}${rest ? `?${rest}` : ''}${window.location.hash}`
    try { window.history.replaceState({}, '', clean) } catch { /* ignore */ }
  }
  return { token, server }
}

export function resolveSessionTitle(roster: RosterData | null, s: SessionBlock): string {
  const m = roster?.labels?.sessions
  const custom = m?.[sessionKey(s.node_ip, s.name)]?.name || m?.[s.name]?.name || m?.[s.entity_id]?.name
  if (custom) return custom
  if (s.title?.trim()) return s.title.trim()
  if (s.generated_title?.trim()) return s.generated_title.trim()
  const prefix = roster?.prefix || 'kore-'
  return s.name.startsWith(prefix) ? s.name.slice(prefix.length) : s.name
}

export function resolveNodeLabel(roster: RosterData | null, ip: string): string {
  const custom = roster?.labels?.nodes?.[ip]?.name
  if (custom) return custom
  return roster?.nodes.find((n) => n.node_ip === ip)?.hostname || ip || 'local'
}

export function reconcileWorkspacesWithRoster(
  prevWorkspaces: Workspace[],
  prevActiveId: string | null,
  roster: RosterData,
): { workspaces: Workspace[]; activeWorkspaceId: string | null } {
  const byKey = new Map<string, SessionBlock>()
  const byEntity = new Map<string, SessionBlock>()
  for (const s of roster.sessions) {
    byKey.set(sessionKey(s.node_ip, s.name), s)
    if (s.entity_id) byEntity.set(s.entity_id, s)
  }
  const unreachable = new Set(roster.unreachable_nodes ?? [])

  let workspaces: Workspace[] = []
  for (const ws of prevWorkspaces) {
    let root = ws.root
    const nextPanes: Record<string, PaneTab> = {}
    let changed = false

    for (const [pid, pane] of Object.entries(ws.panes)) {
      if (pane.kind !== 'terminal') {
        nextPanes[pid] = pane
        continue
      }
      const live =
        byKey.get(sessionKey(pane.node_ip, pane.name)) ||
        (pane.entity_id ? byEntity.get(pane.entity_id) : undefined)
      if (!live) {
        if (unreachable.has(pane.node_ip)) {
          nextPanes[pid] = pane
        } else {
          changed = true
        }
        continue
      }
      const nextCwd = live.live_cwd || live.cwd || pane.cwd
      const nextProvider = live.detected_provider || live.provider || pane.provider
      if (
        pane.entity_id !== live.entity_id ||
        pane.cwd !== nextCwd ||
        pane.provider !== nextProvider ||
        pane.ephemeral !== live.ephemeral
      ) {
        nextPanes[pid] = {
          ...pane,
          entity_id: live.entity_id,
          cwd: nextCwd,
          provider: nextProvider,
          ephemeral: live.ephemeral,
        }
        changed = true
      } else {
        nextPanes[pid] = pane
      }
    }

    // Prune any tree leaves whose pane no longer exists in nextPanes
    const treeIds = collectPaneIds(root)
    let prunedRoot: typeof root | null = root
    for (const tid of treeIds) {
      if (!(tid in nextPanes)) {
        prunedRoot = prunedRoot ? removePaneFromTree(prunedRoot, tid) : null
        changed = true
      }
    }
    if (!prunedRoot || Object.keys(nextPanes).length === 0) continue

    const remainingIds = collectPaneIds(prunedRoot)
    const focusedPaneId = remainingIds.includes(ws.focusedPaneId)
      ? ws.focusedPaneId
      : (remainingIds[0] ?? '')
    const zoomedPaneId =
      ws.zoomedPaneId && remainingIds.includes(ws.zoomedPaneId) ? ws.zoomedPaneId : null

    workspaces.push(
      changed || focusedPaneId !== ws.focusedPaneId || zoomedPaneId !== ws.zoomedPaneId
        ? { ...ws, root: prunedRoot, panes: nextPanes, focusedPaneId, zoomedPaneId }
        : ws,
    )
  }

  let activeWorkspaceId =
    prevActiveId && workspaces.some((w) => w.id === prevActiveId)
      ? prevActiveId
      : (workspaces[0]?.id ?? null)

  if (workspaces.length === 0 && roster.sessions.length > 0) {
    const first = roster.sessions[0]
    const paneId = `pane-${first.entity_id || first.name}`
    const cwd = first.live_cwd || first.cwd || ''
    const ws: Workspace = {
      id: uid('ws'),
      title: cwd ? basenamePath(cwd) : first.name,
      node_ip: first.node_ip,
      cwd,
      root: { type: 'pane', paneId },
      panes: {
        [paneId]: {
          id: paneId, kind: 'terminal', node_ip: first.node_ip, name: first.name,
          entity_id: first.entity_id, cwd, provider: first.detected_provider || first.provider, ephemeral: first.ephemeral,
        },
      },
      focusedPaneId: paneId,
      zoomedPaneId: null,
      updatedAt: Date.now(),
    }
    workspaces = [ws]
    activeWorkspaceId = ws.id
  }
  return { workspaces, activeWorkspaceId }
}

export function insertPaneIntoWorkspaces(
  workspaces: Workspace[],
  activeWorkspaceId: string | null,
  tab: PaneTab,
  meta: { node_ip: string; cwd: string; title?: string },
  opts?: { split?: 'right' | 'down'; asNewWorkspace?: boolean },
): { workspaces: Workspace[]; activeWorkspaceId: string; focusedPaneId: string } {
  const activeWs = workspaces.find((w) => w.id === activeWorkspaceId)
  if (!activeWs || opts?.asNewWorkspace || !opts?.split) {
    if (tab.kind === 'terminal' && !opts?.asNewWorkspace && !opts?.split) {
      for (const ws of workspaces) {
        const hit = Object.values(ws.panes).find(
          (p) => p.kind === 'terminal' && p.node_ip === tab.node_ip && p.name === tab.name,
        )
        if (hit) {
          return {
            workspaces: workspaces.map((w) => (w.id === ws.id ? { ...w, focusedPaneId: hit.id, updatedAt: Date.now() } : w)),
            activeWorkspaceId: ws.id,
            focusedPaneId: hit.id,
          }
        }
      }
    }
    const ws: Workspace = {
      id: uid('ws'),
      title: meta.title || (meta.cwd ? basenamePath(meta.cwd) : undefined),
      node_ip: meta.node_ip,
      cwd: meta.cwd,
      root: { type: 'pane', paneId: tab.id },
      panes: { [tab.id]: tab },
      focusedPaneId: tab.id,
      zoomedPaneId: null,
      updatedAt: Date.now(),
    }
    return { workspaces: [...workspaces, ws], activeWorkspaceId: ws.id, focusedPaneId: tab.id }
  }

  const targetId = activeWs.focusedPaneId || collectPaneIds(activeWs.root)[0]
  const updated: Workspace = {
    ...activeWs,
    root: splitPaneInTree(activeWs.root, targetId, tab.id, opts.split === 'down' ? 'col' : 'row', 0.5),
    panes: { ...activeWs.panes, [tab.id]: tab },
    focusedPaneId: tab.id,
    zoomedPaneId: null,
    updatedAt: Date.now(),
  }
  return {
    workspaces: workspaces.map((w) => (w.id === updated.id ? updated : w)),
    activeWorkspaceId: updated.id,
    focusedPaneId: tab.id,
  }
}

export function closePaneInWorkspaces(
  workspaces: Workspace[],
  activeWorkspaceId: string | null,
  paneId: string,
): { workspaces: Workspace[]; activeWorkspaceId: string | null } | null {
  const ws = workspaces.find((w) => paneId in w.panes)
  if (!ws) return null
  const nextRoot = removePaneFromTree(ws.root, paneId)
  if (!nextRoot) {
    const rest = workspaces.filter((w) => w.id !== ws.id)
    const nextActive = activeWorkspaceId === ws.id ? rest[rest.length - 1]?.id ?? null : activeWorkspaceId
    return { workspaces: rest, activeWorkspaceId: nextActive }
  }
  const nextPanes = { ...ws.panes }
  delete nextPanes[paneId]
  const remaining = collectPaneIds(nextRoot)
  const updated: Workspace = {
    ...ws, root: nextRoot, panes: nextPanes,
    focusedPaneId: ws.focusedPaneId === paneId ? remaining[0] ?? '' : ws.focusedPaneId,
    zoomedPaneId: ws.zoomedPaneId === paneId ? null : ws.zoomedPaneId,
    updatedAt: Date.now(),
  }
  return { workspaces: workspaces.map((w) => (w.id === ws.id ? updated : w)), activeWorkspaceId }
}

export function mutateActiveWorkspace(
  workspaces: Workspace[],
  activeWorkspaceId: string | null,
  fn: (ws: Workspace) => Workspace | null,
): Workspace[] | null {
  const ws = workspaces.find((w) => w.id === activeWorkspaceId)
  if (!ws) return null
  const next = fn(ws)
  return next ? workspaces.map((w) => (w.id === ws.id ? next : w)) : null
}

export function updateRatioInActive(workspaces: Workspace[], activeId: string | null, splitId: string, ratio: number): Workspace[] | null {
  return mutateActiveWorkspace(workspaces, activeId, (ws) => {
    const nextRoot = updateSplitRatioInTree(ws.root, splitId, ratio)
    return nextRoot === ws.root ? null : { ...ws, root: nextRoot, updatedAt: Date.now() }
  })
}

export function balanceActiveWorkspace(workspaces: Workspace[], activeId: string | null): Workspace[] | null {
  return mutateActiveWorkspace(workspaces, activeId, (ws) => ({
    ...ws, root: balanceSplitTree(ws.root), updatedAt: Date.now(),
  }))
}

let lastAlertCount = 0

export function syncDocumentTitleAndBadge(opts: {
  roster: RosterData | null
  activities: ActivityRecord[]
  workspaces: Workspace[]
  activeWorkspaceId: string | null
  mainView: 'workspace' | 'overview'
  soundEnabled: boolean
}): void {
  if (typeof document === 'undefined') return
  const attention = new Set<string>()
  for (const s of opts.roster?.sessions ?? []) {
    if (s.state === 'waiting') attention.add(sessionKey(s.node_ip, s.name))
  }
  for (const a of opts.activities) {
    if (a.state === 'blocked' || a.state === 'error') attention.add(a.session_key || sessionKey(a.node_ip, a.name))
  }
  const count = attention.size
  if (count > lastAlertCount && opts.soundEnabled) playNotificationChime()
  lastAlertCount = count

  const ws = opts.workspaces.find((w) => w.id === opts.activeWorkspaceId)
  const pane = ws ? ws.panes[ws.focusedPaneId] : null
  const label =
    opts.mainView === 'overview' ? 'Overview'
    : pane?.kind === 'terminal' ? pane.label || pane.name
    : pane?.kind === 'files' ? basenamePath(pane.path)
    : ws?.title || ''
  const prefix = count > 0 ? `(${count}) ` : ''
  document.title = label ? `${prefix}${label} — Kore` : `${prefix}Kore`

  try {
    const nav = navigator as Navigator & {
      setAppBadge?: (n?: number) => Promise<void>
      clearAppBadge?: () => Promise<void>
    }
    if (count > 0) nav.setAppBadge?.(count).catch(() => undefined)
    else nav.clearAppBadge?.().catch(() => undefined)
  } catch { /* ignore */ }
}

export function deriveProfileName(baseUrl: string, preferred?: string): string {
  if (preferred?.trim()) return preferred.trim()
  try {
    return new URL(baseUrl).host
  } catch {
    return 'Kore Server'
  }
}

export function mergeRecentDir(
  recentDirs: Record<string, string[]>,
  nodeKey: string,
  dir: string,
): Record<string, string[]> {
  if (!dir) return recentDirs
  const prev = recentDirs[nodeKey] ?? []
  return { ...recentDirs, [nodeKey]: [dir, ...prev.filter((d) => d !== dir)].slice(0, 12) }
}

