import { useSyncExternalStore } from 'react'
import { nodeName, nodeOrder, type NodeView } from '@/lib/kore'
import type { Labels, Session } from '@/lib/types'

const STORAGE_KEY = 'kore.projects.v1'

export type SidebarGroupMode = 'project' | 'node'

export interface SavedProject {
  key: string
  node_ip: string
  cwd: string
  alias?: string
}

export interface ProjectGroup {
  key: string
  node_ip: string
  nodeLabel: string
  nodeColor?: string
  cwd: string
  name: string
  pinned: boolean
  saved: boolean
  items: Session[]
}

interface ProjectsState {
  groupMode: SidebarGroupMode
  savedProjects: SavedProject[]
  pinnedProjects: string[]
  collapsed: Record<string, boolean>
  nodeFilter: string
}

export function normalizeProjectPath(raw?: string): string {
  const trimmed = (raw || '').trim()
  if (!trimmed || trimmed === '~') return '~'
  if (trimmed === '/') return '/'
  return trimmed.replace(/\/+$/, '') || '/'
}

export function projectKey(nodeIp: string, cwd?: string): string {
  return `${nodeIp}::${normalizeProjectPath(cwd)}`
}

export function projectBaseName(cwd?: string): string {
  const norm = normalizeProjectPath(cwd)
  if (norm === '~' || norm === '/') return norm
  const parts = norm.split('/').filter(Boolean)
  return parts[parts.length - 1] || norm
}

function loadState(): ProjectsState {
  try {
    const raw = JSON.parse(localStorage.getItem(STORAGE_KEY) || '{}') as Partial<ProjectsState>
    return {
      groupMode: raw.groupMode === 'node' ? 'node' : 'project',
      savedProjects: Array.isArray(raw.savedProjects) ? raw.savedProjects : [],
      pinnedProjects: Array.isArray(raw.pinnedProjects) ? raw.pinnedProjects : [],
      collapsed: raw.collapsed && typeof raw.collapsed === 'object' ? raw.collapsed : {},
      nodeFilter: typeof raw.nodeFilter === 'string' ? raw.nodeFilter : '',
    }
  } catch {
    return {
      groupMode: 'project',
      savedProjects: [],
      pinnedProjects: [],
      collapsed: {},
      nodeFilter: '',
    }
  }
}

let state: ProjectsState = loadState()
const listeners = new Set<() => void>()

function commit(next: ProjectsState) {
  state = next
  try {
    localStorage.setItem(STORAGE_KEY, JSON.stringify(state))
  } catch {
    /* ignore quota errors */
  }
  for (const fn of listeners) fn()
}

export const projectsStore = {
  get(): ProjectsState {
    return state
  },

  setGroupMode(groupMode: SidebarGroupMode) {
    if (state.groupMode === groupMode) return
    commit({ ...state, groupMode })
  },

  setNodeFilter(nodeFilter: string) {
    if (state.nodeFilter === nodeFilter) return
    commit({ ...state, nodeFilter })
  },

  toggleCollapse(key: string) {
    commit({
      ...state,
      collapsed: { ...state.collapsed, [key]: !state.collapsed[key] },
    })
  },

  addProject(node_ip: string, rawCwd: string, alias?: string): SavedProject {
    const cwd = normalizeProjectPath(rawCwd)
    const key = projectKey(node_ip, cwd)
    const cleanAlias = alias?.trim() || undefined
    const existing = state.savedProjects.find((p) => p.key === key)
    const nextSaved = existing
      ? state.savedProjects.map((p) => (p.key === key ? { ...p, alias: cleanAlias ?? p.alias } : p))
      : [...state.savedProjects, { key, node_ip, cwd, alias: cleanAlias }]
    commit({ ...state, savedProjects: nextSaved })
    return { key, node_ip, cwd, alias: cleanAlias }
  },

  removeProject(key: string) {
    commit({
      ...state,
      savedProjects: state.savedProjects.filter((p) => p.key !== key),
      pinnedProjects: state.pinnedProjects.filter((k) => k !== key),
    })
  },

  togglePinProject(key: string, node_ip: string, rawCwd: string) {
    const isPinned = state.pinnedProjects.includes(key)
    const nextPinned = isPinned
      ? state.pinnedProjects.filter((k) => k !== key)
      : [...state.pinnedProjects, key]
    // Ensure pinned project stays saved so it doesn't vanish when its last session stops
    let nextSaved = state.savedProjects
    if (!isPinned && !state.savedProjects.some((p) => p.key === key)) {
      nextSaved = [...state.savedProjects, { key, node_ip, cwd: normalizeProjectPath(rawCwd) }]
    }
    commit({ ...state, pinnedProjects: nextPinned, savedProjects: nextSaved })
  },
}

export function useProjectsState(): ProjectsState {
  return useSyncExternalStore(
    (l) => {
      listeners.add(l)
      return () => listeners.delete(l)
    },
    () => state,
  )
}

/**
 * Aggregate persistent sessions + saved projects into T3-style ProjectGroups
 * keyed by `(node_ip, normalized_folder_path)`.
 */
export function buildProjectGroups(
  sessions: Session[],
  nodes: Record<string, NodeView>,
  labels: Labels,
  savedProjects: SavedProject[],
  pinnedProjects: string[],
): ProjectGroup[] {
  const pinnedSet = new Set(pinnedProjects)
  const savedByKey = new Map<string, SavedProject>()
  for (const sp of savedProjects) savedByKey.set(sp.key, sp)

  const byKey = new Map<string, ProjectGroup>()

  const ensureGroup = (node_ip: string, rawCwd?: string): ProjectGroup => {
    const cwd = normalizeProjectPath(rawCwd)
    const key = projectKey(node_ip, cwd)
    let g = byKey.get(key)
    if (!g) {
      const sp = savedByKey.get(key)
      g = {
        key,
        node_ip,
        nodeLabel: nodeName(node_ip, nodes, labels),
        nodeColor: nodes[node_ip]?.color,
        cwd,
        name: sp?.alias || projectBaseName(cwd),
        pinned: pinnedSet.has(key),
        saved: Boolean(sp),
        items: [],
      }
      byKey.set(key, g)
    }
    return g
  }

  for (const sp of savedProjects) {
    // Only show saved projects for known nodes (or if nodes haven't loaded yet)
    if (Object.keys(nodes).length === 0 || nodes[sp.node_ip]) {
      ensureGroup(sp.node_ip, sp.cwd)
    }
  }

  for (const s of sessions) {
    if (s.ephemeral) continue
    const cwd = s.live_cwd || s.cwd || '~'
    ensureGroup(s.node_ip, cwd).items.push(s)
  }

  const list = Array.from(byKey.values())
  list.sort((a, b) => {
    if (a.pinned !== b.pinned) return a.pinned ? -1 : 1
    const na = nodeOrder(a.node_ip, nodes)
    const nb = nodeOrder(b.node_ip, nodes)
    if (na !== nb) return na < nb ? -1 : 1
    return a.name.localeCompare(b.name)
  })
  return list
}
