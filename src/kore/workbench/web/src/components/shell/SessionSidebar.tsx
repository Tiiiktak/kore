import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import {
  BellOff,
  ChevronRight,
  Columns2,
  Folder,
  FolderOpen,
  FolderPlus,
  Globe,
  Keyboard,
  Layers,
  LayoutGrid,
  Loader2,
  Maximize2,
  MessageSquare,
  Minimize2,
  MoreHorizontal,
  PanelBottomClose,
  PanelLeftClose,
  PanelRightClose,
  PanelTop,
  PanelTopClose,
  Pause,
  Pencil,
  PictureInPicture2,
  Pin,
  PinOff,
  Play,
  Plus,
  RefreshCw,
  Search,
  Server,
  Sparkles,
  Terminal,
  Trash2,
  X,
} from 'lucide-react'
import { toast } from 'sonner'
import { Button } from '@/components/ui/button'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'
import { BrandMark } from '@/components/BrandMark'
import { openCommandPalette } from '@/components/CommandPalette'
import { Hint } from '@/components/Hint'
import { Segmented } from '@/components/Segmented'
import { SettingsMenu } from '@/components/SettingsMenu'
import { isSignalState, StatusDot } from '@/components/StatusDot'
import { useQuickTerminal } from '@/hooks/useQuickTerminal'
import { useSysinfo } from '@/hooks/useSysinfo'
import { activityStore, useActivityStore } from '@/lib/activity'
import { kFsRoots, kPost, type NodeMetrics } from '@/lib/api'
import { formatChordForDisplay, keybindingsStore, useKeybindings } from '@/lib/keybindings'
import {
  buildNodes,
  effectiveSessionCwd,
  effectiveSessionProgram,
  effectiveSessionProvider,
  emptyLabels,
  nodeName,
  nodeOrder,
  sessKey,
  sessName,
  sessionDisplayTitle,
  sessionLiveStatusLabel,
  sessionStopConfirmText,
} from '@/lib/kore'
import {
  paneStore,
  tabTitle,
  usePaneState,
  workspaceOrderedTabs,
  workspaceTitle,
} from '@/lib/pane/store'
import type { DockPosition, FloatingPaneItem, PaneTab, Workspace } from '@/lib/pane/types'
import {
  normalizeProjectPath,
  projectBaseName,
  projectKey,
  projectsStore,
  useProjectsState,
} from '@/lib/projects'
import { useRosterCtx } from '@/lib/roster-context'
import { effectiveState, markActed, useSeenVersion } from '@/lib/seen'
import type { Session } from '@/lib/types'
import { openNewSessionDialog, openSettings, setUi } from '@/lib/ui'
import { cn } from '@/lib/utils'
import { NewTabPopover } from '@/components/pane/NewTabPopover'
import { AddProjectDialog } from './AddProjectDialog'
import { ProgramIcon, ProgressPie } from './ProgramIcon'

const MIN_W = 228
const MAX_W = 420

function nodeHealthInfo(sys?: NodeMetrics): { level: 0 | 1 | 2; title: string } | null {
  if (!sys) return null
  const parts: string[] = []
  let level: 0 | 1 | 2 = 0
  const bump = (l: 0 | 1 | 2) => {
    if (l > level) level = l
  }
  if (sys.load1 != null) {
    const ratio = sys.cpus ? sys.load1 / sys.cpus : 0
    bump(ratio >= 1.5 ? 2 : ratio >= 1 ? 1 : 0)
    parts.push(`负载 ${sys.load1.toFixed(1)}${sys.cpus ? '/' + sys.cpus : ''}`)
  }
  if (sys.mem_total_kb) {
    const pct = Math.round((100 * (sys.mem_total_kb - (sys.mem_avail_kb ?? 0))) / sys.mem_total_kb)
    bump(pct >= 90 ? 2 : pct >= 75 ? 1 : 0)
    parts.push(`内存 ${pct}%`)
  }
  if (sys.disk_total_kb) {
    const pct = Math.round((100 * (sys.disk_used_kb ?? 0)) / sys.disk_total_kb)
    bump(pct >= 90 ? 2 : pct >= 75 ? 1 : 0)
    parts.push(`磁盘 ${pct}%`)
  }
  if (sys.gpus?.length) {
    const avg = Math.round(sys.gpus.reduce((a, g) => a + g.util, 0) / sys.gpus.length)
    bump(avg >= 90 ? 2 : avg >= 75 ? 1 : 0)
    parts.push(`GPU ${avg}%×${sys.gpus.length}`)
  }
  if (!parts.length) return null
  return { level, title: parts.join(' · ') }
}

function activityToSignalState(actState?: string | null): string | undefined {
  switch (actState) {
    case 'blocked':
      return 'waiting'
    case 'error':
      return 'dead'
    case 'working':
      return 'busy'
    case 'done':
      return 'done'
    default:
      return undefined
  }
}

function stateRank(st?: string): number {
  switch (st) {
    case 'waiting':
      return 0
    case 'dead':
      return 1
    case 'busy':
      return 2
    case 'done':
      return 3
    default:
      return 4
  }
}

interface WorkspaceProjectGroup {
  key: string
  node_ip: string
  nodeLabel: string
  nodeColor?: string
  cwd: string
  name: string
  pinned: boolean
  saved: boolean
  workspaces: Workspace[]
  floatingPanes: FloatingPaneItem[]
}

export function SessionSidebar({
  mobile = false,
  mobileHome = false,
  altHeld = false,
  dockPosition,
  onAfterSelect,
  onOpenOverview,
  onOpenShortcuts,
  onOpenActivity,
  onOpenHostManager,
}: {
  mobile?: boolean
  mobileHome?: boolean
  altHeld?: boolean
  dockPosition?: DockPosition
  onAfterSelect?: () => void
  onOpenOverview?: () => void
  onOpenShortcuts?: () => void
  onOpenActivity?: () => void
  onOpenHostManager?: () => void
}) {
  const pane = usePaneState()
  const act = useActivityStore()
  const projState = useProjectsState()
  useKeybindings()
  useSeenVersion()
  const effectiveDock: DockPosition = mobile ? 'left' : (dockPosition ?? pane.dockPosition ?? 'left')
  const isHorizontal = !mobile && (effectiveDock === 'top' || effectiveDock === 'bottom')
  const { roster, loading, error, refreshing, refresh, fetchedAt } = useRosterCtx()
  const sysinfo = useSysinfo()
  const quickTerm = useQuickTerminal()
  const [filter, setFilter] = useState('')
  const [openMenuKey, setOpenMenuKey] = useState<string | null>(null)
  const [addProjOpen, setAddProjOpen] = useState(false)
  const [draggingResize, setDraggingResize] = useState(false)
  const [killTarget, setKillTarget] = useState<{ session: Session; displayName: string } | null>(null)
  const [killing, setKilling] = useState(false)
  const startXRef = useRef(0)
  const startWRef = useRef(pane.leftWidth)

  const kbPalette = formatChordForDisplay(keybindingsStore.getBindingForCommand('palette.open'))
  const kbActivity = formatChordForDisplay(keybindingsStore.getBindingForCommand('activity.toggle'))
  const kbCycleDock = formatChordForDisplay(keybindingsStore.getBindingForCommand('chrome.cycle_dock'))
  const kbToggleSidebar = formatChordForDisplay(keybindingsStore.getBindingForCommand('chrome.toggle_sidebar'))
  const kbShortcuts = formatChordForDisplay(keybindingsStore.getBindingForCommand('shortcuts.toggle'))

  const collapseLabel =
    effectiveDock === 'right'
      ? '折叠右侧栏'
      : effectiveDock === 'top'
        ? '折叠顶栏'
        : effectiveDock === 'bottom'
          ? '折叠底栏'
          : '折叠左侧栏'
  const CollapseIcon =
    effectiveDock === 'right'
      ? PanelRightClose
      : effectiveDock === 'top'
        ? PanelTopClose
        : effectiveDock === 'bottom'
          ? PanelBottomClose
          : PanelLeftClose

  const prefix = roster?.prefix || 'kore-'
  const labels = roster?.labels || emptyLabels
  const nodes = useMemo(() => buildNodes(roster?.nodes || []), [roster])
  const nodeIps = useMemo(
    () => Object.keys(nodes).sort((a, b) => (nodeOrder(a, nodes) < nodeOrder(b, nodes) ? -1 : 1)),
    [nodes],
  )
  const allSessions = useMemo(() => roster?.sessions ?? [], [roster?.sessions])
  const persistentSessions = useMemo(
    () => allSessions.filter((s) => !s.ephemeral),
    [allSessions],
  )
  const sessionByKey = useMemo(() => {
    const map = new Map<string, Session>()
    for (const s of allSessions) map.set(sessKey(s), s)
    return map
  }, [allSessions])

  const visible = paneStore.visibleSessionKeys()

  const effectiveNodeFilter =
    projState.nodeFilter && nodes[projState.nodeFilter] ? projState.nodeFilter : ''

  // Active non-empty workspaces in stable user order
  const allWorkspaces = useMemo(() => {
    const out: Workspace[] = []
    for (const wid of pane.workspaceOrder) {
      const ws = pane.workspaces[wid]
      if (!ws) continue
      const tabs = workspaceOrderedTabs(ws)
      if (tabs.length === 0 && !ws.title && !ws.pinned) continue
      out.push(ws)
    }
    return out
  }, [pane.workspaceOrder, pane.workspaces])

  const workspacePrimarySession = useCallback(
    (ws: Workspace): Session | undefined => {
      const panes = workspaceOrderedTabs(ws)
      const primaryTab =
        panes.find((t) => t.kind === 'chat') ||
        panes.find((t) => t.kind === 'terminal' && !t.ephemeral) ||
        panes[0]
      if (primaryTab && (primaryTab.kind === 'chat' || primaryTab.kind === 'terminal')) {
        return sessionByKey.get(`${primaryTab.node_ip}/${primaryTab.name}`)
      }
      return undefined
    },
    [sessionByKey],
  )

  const workspaceEffectiveCwd = useCallback(
    (ws: Workspace): string => {
      const s = workspacePrimarySession(ws)
      return s ? effectiveSessionCwd(s) : ws.cwd
    },
    [workspacePrimarySession],
  )

  const workspaceMatchesFilter = useCallback(
    (ws: Workspace, q: string): boolean => {
      if (effectiveNodeFilter && ws.node_ip !== effectiveNodeFilter) return false
      if (!q) return true
      const primarySess = workspacePrimarySession(ws)
      const title = primarySess
        ? sessionDisplayTitle(primarySess, labels.sessions[sessKey(primarySess)]?.name)
        : workspaceTitle(ws, labels, prefix)
      const liveCwd = workspaceEffectiveCwd(ws)
      const nLabel = nodeName(ws.node_ip, nodes, labels)
      const pName = projectBaseName(liveCwd)
      const tabParts = workspaceOrderedTabs(ws).map((t) => {
        if (t.kind === 'chat' || t.kind === 'terminal') {
          const s = sessionByKey.get(`${t.node_ip}/${t.name}`)
          const sTitle = s
            ? sessionDisplayTitle(s, labels.sessions[sessKey(s)]?.name)
            : tabTitle(t, labels, prefix)
          return `${sTitle} ${t.name} ${s ? effectiveSessionProvider(s) : t.provider || ''} ${s?.fg_process || ''} ${s?.first_prompt || ''}`
        }
        return tabTitle(t, labels, prefix)
      })
      const hay = `${title} ${nLabel} ${ws.node_ip} ${pName} ${liveCwd} ${tabParts.join(' ')}`.toLowerCase()
      return hay.includes(q)
    },
    [effectiveNodeFilter, labels, prefix, nodes, sessionByKey, workspaceEffectiveCwd, workspacePrimarySession],
  )

  const filteredWorkspaces = useMemo(() => {
    const q = filter.trim().toLowerCase()
    return allWorkspaces.filter((ws) => workspaceMatchesFilter(ws, q))
  }, [allWorkspaces, filter, workspaceMatchesFilter])

  const filteredFloatingPanes = useMemo(() => {
    const q = filter.trim().toLowerCase()
    return pane.floatingPanes.filter((flt) => {
      const nodeIp = 'node_ip' in flt.tab ? flt.tab.node_ip : ''
      if (effectiveNodeFilter && nodeIp !== effectiveNodeFilter) return false
      if (!q) return true
      const title = tabTitle(flt.tab, labels, prefix)
      const nLabel = nodeIp ? nodeName(nodeIp, nodes, labels) : '本机'
      const rawCwd =
        flt.tab.kind === 'chat' || flt.tab.kind === 'terminal'
          ? flt.tab.cwd || ''
          : flt.tab.kind === 'files'
            ? flt.tab.path
            : ''
      const hay = `${title} ${nLabel} ${nodeIp} ${rawCwd} ${'name' in flt.tab ? flt.tab.name : ''} 悬浮`.toLowerCase()
      return hay.includes(q)
    })
  }, [pane.floatingPanes, effectiveNodeFilter, filter, labels, prefix, nodes])

  const pinnedWorkspaces = useMemo(
    () => filteredWorkspaces.filter((ws) => ws.pinned),
    [filteredWorkspaces],
  )

  const projectGroups = useMemo<WorkspaceProjectGroup[]>(() => {
    const q = filter.trim().toLowerCase()
    const pinnedProjSet = new Set(projState.pinnedProjects)
    const savedByKey = new Map(projState.savedProjects.map((p) => [p.key, p]))
    const byKey = new Map<string, WorkspaceProjectGroup>()

    const ensure = (node_ip: string, rawCwd?: string): WorkspaceProjectGroup => {
      const cwd = normalizeProjectPath(rawCwd)
      const key = projectKey(node_ip, cwd)
      let g = byKey.get(key)
      if (!g) {
        const sp = savedByKey.get(key)
        g = {
          key,
          node_ip,
          nodeLabel: node_ip ? nodeName(node_ip, nodes, labels) : '本机',
          nodeColor: nodes[node_ip]?.color,
          cwd,
          name: sp?.alias || projectBaseName(cwd),
          pinned: pinnedProjSet.has(key),
          saved: Boolean(sp),
          workspaces: [],
          floatingPanes: [],
        }
        byKey.set(key, g)
      }
      return g
    }

    for (const sp of projState.savedProjects) {
      if (effectiveNodeFilter && sp.node_ip !== effectiveNodeFilter) continue
      if (Object.keys(nodes).length === 0 || nodes[sp.node_ip]) {
        ensure(sp.node_ip, sp.cwd)
      }
    }

    for (const ws of filteredWorkspaces) {
      ensure(ws.node_ip, workspaceEffectiveCwd(ws)).workspaces.push(ws)
    }

    for (const flt of filteredFloatingPanes) {
      const nodeIp = 'node_ip' in flt.tab ? flt.tab.node_ip : ''
      const sess =
        flt.tab.kind === 'chat' || flt.tab.kind === 'terminal'
          ? sessionByKey.get(`${flt.tab.node_ip}/${flt.tab.name}`)
          : undefined
      const rawCwd =
        (sess ? effectiveSessionCwd(sess) : '') ||
        (flt.tab.kind === 'chat' || flt.tab.kind === 'terminal'
          ? flt.tab.cwd
          : flt.tab.kind === 'files'
            ? flt.tab.path
            : '~')
      ensure(nodeIp, rawCwd || '~').floatingPanes.push(flt)
    }

    const list = Array.from(byKey.values()).filter((g) => {
      if (!q) return true
      if (g.workspaces.length > 0 || g.floatingPanes.length > 0) return true
      return `${g.name} ${g.cwd} ${g.nodeLabel}`.toLowerCase().includes(q)
    })

    list.sort((a, b) => {
      if (a.pinned !== b.pinned) return a.pinned ? -1 : 1
      const na = nodeOrder(a.node_ip, nodes)
      const nb = nodeOrder(b.node_ip, nodes)
      if (na !== nb) return na < nb ? -1 : 1
      return a.name.localeCompare(b.name)
    })
    return list
  }, [
    filteredWorkspaces,
    filteredFloatingPanes,
    projState.savedProjects,
    projState.pinnedProjects,
    effectiveNodeFilter,
    filter,
    nodes,
    labels,
    sessionByKey,
    workspaceEffectiveCwd,
  ])

  const nodeGroups = useMemo(() => {
    const byNode = new Map<string, { workspaces: Workspace[]; floatingPanes: FloatingPaneItem[] }>()
    const ensureNode = (ip: string) => {
      let entry = byNode.get(ip)
      if (!entry) {
        entry = { workspaces: [], floatingPanes: [] }
        byNode.set(ip, entry)
      }
      return entry
    }
    for (const ws of filteredWorkspaces) {
      ensureNode(ws.node_ip || 'local').workspaces.push(ws)
    }
    for (const flt of filteredFloatingPanes) {
      const ip = ('node_ip' in flt.tab ? flt.tab.node_ip : '') || 'local'
      ensureNode(ip).floatingPanes.push(flt)
    }
    return [...byNode.keys()]
      .sort((a, b) => (nodeOrder(a, nodes) < nodeOrder(b, nodes) ? -1 : 1))
      .map((ip) => {
        const entry = byNode.get(ip)!
        return {
          ip,
          label: ip === 'local' ? '未分组' : nodeName(ip, nodes, labels),
          color: nodes[ip]?.color || 'var(--muted-foreground)',
          workspaces: entry.workspaces,
          floatingPanes: entry.floatingPanes,
        }
      })
  }, [filteredWorkspaces, filteredFloatingPanes, nodes, labels])

  const selectWorkspace = useCallback(
    (ws: Workspace) => {
      // Mark any waiting sessions inside this workspace as acted when entering
      for (const tab of workspaceOrderedTabs(ws)) {
        if (tab.kind === 'chat' || tab.kind === 'terminal') {
          const s = sessionByKey.get(`${tab.node_ip}/${tab.name}`)
          if (s && effectiveState(s, visible, fetchedAt) === 'waiting') {
            markActed(sessKey(s))
            refresh()
          }
        }
      }
      paneStore.activateWorkspace(ws.id)
      onAfterSelect?.()
    },
    [fetchedAt, onAfterSelect, refresh, sessionByKey, visible],
  )

  const openFilesAt = useCallback(
    (nodeIp: string, rawPath?: string, splitRight = false) => {
      const nLabel = nodeName(nodeIp, nodes, labels)
      const directCwd = rawPath && rawPath.startsWith('/') ? rawPath : ''
      paneStore.setMainMode('workbench')
      if (directCwd) {
        paneStore.openFiles(
          { node_ip: nodeIp, root: directCwd, path: directCwd, nodeName: nLabel },
          splitRight ? { split: 'right' } : undefined,
        )
        onAfterSelect?.()
        return
      }
      void kFsRoots(nodeIp)
        .then((res) => {
          const first = res.ok && res.roots?.length ? res.roots[0].path : '/'
          paneStore.openFiles(
            { node_ip: nodeIp, root: first, path: first, nodeName: nLabel },
            splitRight ? { split: 'right' } : undefined,
          )
        })
        .catch(() => {
          paneStore.openFiles(
            { node_ip: nodeIp, root: '/', path: '/', nodeName: nLabel },
            splitRight ? { split: 'right' } : undefined,
          )
        })
      onAfterSelect?.()
    },
    [labels, nodes, onAfterSelect],
  )

  const spawnProjectTerminalWorkspace = useCallback(
    (proj: WorkspaceProjectGroup) => {
      void quickTerm
        .spawn({
          nodeIp: proj.node_ip,
          cwd: proj.cwd,
          ephemeral: false,
          asNewWorkspace: true,
        })
        .then((ok) => {
          if (ok && mobile) onAfterSelect?.()
        })
    },
    [mobile, onAfterSelect, quickTerm],
  )

  const addSplitTerminalToWorkspace = useCallback(
    (ws: Workspace) => {
      paneStore.activateWorkspace(ws.id)
      const panes = workspaceOrderedTabs(ws)
      const primary = panes.find((t) => t.kind === 'chat' || t.kind === 'terminal')
      const liveSess = primary ? sessionByKey.get(`${primary.node_ip}/${primary.name}`) : null
      void quickTerm.spawn({
        split: 'right',
        contextSession: liveSess,
        nodeIp: ws.node_ip || undefined,
        cwd: workspaceEffectiveCwd(ws) || undefined,
        ephemeral: false,
      })
      if (mobile) onAfterSelect?.()
    },
    [mobile, onAfterSelect, quickTerm, sessionByKey, workspaceEffectiveCwd],
  )

  const confirmKill = async () => {
    if (!killTarget || killing) return
    setKilling(true)
    try {
      paneStore.clearUndoProtected(killTarget.session.node_ip, killTarget.session.name)
      await kPost('stop', { node_ip: killTarget.session.node_ip, name: killTarget.session.name })
      toast('已结束会话', { description: killTarget.displayName })
      setKillTarget(null)
      setTimeout(refresh, 1200)
    } catch (e) {
      toast.error('结束失败', { description: (e as Error).message })
    } finally {
      setKilling(false)
    }
  }

  // Smooth horizontal drag resizer (adapts direction for left vs right dock; cleans up on blur)
  useEffect(() => {
    if (!draggingResize) return
    const onMove = (e: PointerEvent) => {
      const delta = effectiveDock === 'right' ? startXRef.current - e.clientX : e.clientX - startXRef.current
      const next = Math.max(MIN_W, Math.min(MAX_W, Math.round(startWRef.current + delta)))
      paneStore.setLeftWidth(next)
    }
    const onUp = () => {
      setDraggingResize(false)
      paneStore.flushPersist()
    }
    window.addEventListener('pointermove', onMove)
    window.addEventListener('pointerup', onUp)
    window.addEventListener('pointercancel', onUp)
    window.addEventListener('blur', onUp)
    return () => {
      window.removeEventListener('pointermove', onMove)
      window.removeEventListener('pointerup', onUp)
      window.removeEventListener('pointercancel', onUp)
      window.removeEventListener('blur', onUp)
    }
  }, [draggingResize, effectiveDock])

  const totalSessions = persistentSessions.length
  const needsYou =
    persistentSessions.some((s) => effectiveState(s, visible, fetchedAt) === 'waiting') ||
    act.records.some((r) => r.state === 'blocked' || r.state === 'error')
  const doneSomewhere =
    !needsYou &&
    (persistentSessions.some((s) => effectiveState(s, visible, fetchedAt) === 'done') ||
      act.records.some((r) => r.state === 'done'))
  const version = roster?.version || ''
  const versionLabel = version ? (version.startsWith('v') ? version : `v${version}`) : '状态'
  const hasDegradedNodes = Boolean(
    roster?.stale || (roster?.unreachable_nodes && roster.unreachable_nodes.length > 0),
  )
  const healthDotCls = error
    ? 'bg-[var(--bad)]'
    : hasDegradedNodes
      ? 'bg-[var(--warn)]'
      : ''
  const healthHint = error
    ? `连接异常 · ${error}`
    : hasDegradedNodes
      ? `部分节点离线或数据过期${version ? ` · ${versionLabel}` : ''}`
      : version
        ? `版本与升级 · ${versionLabel}`
        : '版本与升级'

  const renderPaneChip = (tab: PaneTab, isPrimary: boolean) => {
    const title = tabTitle(tab, labels, prefix)
    if (tab.kind === 'chat') {
      return (
        <span
          key={tab.id}
          className="inline-flex max-w-[110px] items-center gap-1 rounded bg-[var(--claude)]/10 px-1.5 py-0.5 text-[10.5px] text-[var(--claude)]"
        >
          <MessageSquare className="size-2.5 shrink-0" />
          <span className="truncate">{isPrimary ? '对话' : title}</span>
        </span>
      )
    }
    if (tab.kind === 'terminal') {
      return (
        <span
          key={tab.id}
          className={cn(
            'inline-flex max-w-[110px] items-center gap-1 rounded px-1.5 py-0.5 text-[10.5px]',
            tab.ephemeral
              ? 'bg-emerald-500/12 text-emerald-500 dark:text-emerald-400'
              : 'bg-foreground/[0.06] text-muted-foreground',
          )}
        >
          <Terminal className="size-2.5 shrink-0" />
          <span className="truncate">{tab.ephemeral ? title : isPrimary ? '终端' : title}</span>
        </span>
      )
    }
    if (tab.kind === 'files') {
      return (
        <span
          key={tab.id}
          className="bg-info-bg/70 text-info inline-flex max-w-[96px] items-center gap-1 rounded px-1.5 py-0.5 text-[10.5px]"
        >
          <Folder className="size-2.5 shrink-0" />
          <span className="truncate">{title}</span>
        </span>
      )
    }
    if (tab.kind === 'browser') {
      return (
        <span
          key={tab.id}
          className="bg-info-bg/70 text-info inline-flex max-w-[96px] items-center gap-1 rounded px-1.5 py-0.5 text-[10.5px]"
        >
          <Globe className="size-2.5 shrink-0" />
          <span className="truncate">{title}</span>
        </span>
      )
    }
    return null
  }

  const pausedSet = useMemo(() => new Set(pane.pausedHosts || []), [pane.pausedHosts])
  const unreachableSet = useMemo(
    () => new Set(roster?.unreachable_nodes || []),
    [roster?.unreachable_nodes],
  )
  const resumeHost = useCallback(
    (ip: string) => {
      paneStore.toggleHostPaused(ip)
      toast.success('已恢复主机连接', { description: `${nodeName(ip, nodes, labels)} (${ip})` })
      setTimeout(refresh, 350)
    },
    [labels, nodes, refresh],
  )

  const renderWorkspaceRow = (
    ws: Workspace,
    opts: { scopeId: string; showProjectMeta?: boolean; showNodeMeta?: boolean; indent?: boolean },
  ) => {
    const panes = workspaceOrderedTabs(ws)
    const primaryTab =
      panes.find((t) => t.kind === 'chat') ||
      panes.find((t) => t.kind === 'terminal' && !t.ephemeral) ||
      panes[0]
    const primarySession =
      primaryTab && (primaryTab.kind === 'chat' || primaryTab.kind === 'terminal')
        ? sessionByKey.get(`${primaryTab.node_ip}/${primaryTab.name}`)
        : undefined
    const primaryKey =
      primaryTab && (primaryTab.kind === 'chat' || primaryTab.kind === 'terminal')
        ? `${primaryTab.node_ip}/${primaryTab.name}`
        : ''
    const title = primarySession
      ? sessionDisplayTitle(primarySession, labels.sessions[primaryKey]?.name)
      : workspaceTitle(ws, labels, prefix)
    const liveCwd = primarySession ? effectiveSessionCwd(primarySession) : ws.cwd
    const isActive = pane.mainMode === 'workbench' && pane.activeWorkspaceId === ws.id
    const menuId = `${opts.scopeId}:${ws.id}`
    const menuOpen = openMenuKey === menuId
    const isMultiPane = panes.length > 1
    const wsIndex = pane.workspaceOrder.indexOf(ws.id)
    const primaryAct = primaryKey ? act.bySession[primaryKey]?.[0] ?? null : null
    const isMuted = primaryKey ? act.mutedSessions.includes(primaryKey) : false
    const isUnread = primaryKey ? act.unreadSessions.includes(primaryKey) : false
    const primaryProgram = primarySession
      ? effectiveSessionProgram(primarySession, primaryAct?.app)
      : primaryAct?.app || (primaryTab && 'provider' in primaryTab ? primaryTab.provider : '') || ''

    // Aggregate highest-priority live state across all panes in this workspace (roster + live OSC 7501 activityStore)
    let aggState: string | undefined
    let aggProgress: { progress: number; state: 'working' | 'blocked' } | null = null
    for (const t of panes) {
      if (t.kind !== 'chat' && t.kind !== 'terminal') continue
      const key = `${t.node_ip}/${t.name}`
      const s = sessionByKey.get(key)
      const rec = act.bySession[key]?.[0] ?? null
      const rosterSt = s ? effectiveState(s, visible, fetchedAt) : undefined
      const actSig = activityToSignalState(rec?.state)
      const candidates = [rosterSt, actSig].filter((x): x is string => Boolean(x))
      for (const st of candidates) {
        if (!aggState || stateRank(st) < stateRank(aggState)) aggState = st
      }
      if (
        !aggProgress &&
        typeof rec?.progress === 'number' &&
        (rec.state === 'working' || rec.state === 'blocked') &&
        activityStore.shouldShowTabBadge(rec.state)
      ) {
        aggProgress = { progress: rec.progress, state: rec.state }
      }
    }

    const nLabel = ws.node_ip ? nodeName(ws.node_ip, nodes, labels) : ''
    const nColor = ws.node_ip ? nodes[ws.node_ip]?.color : undefined
    const hostPaused = Boolean(ws.node_ip && pausedSet.has(ws.node_ip))
    const hostUnreachable = Boolean(ws.node_ip && unreachableSet.has(ws.node_ip))
    const showPrimaryProgress = Boolean(aggProgress)
    const showAggStatusDot =
      isSignalState(aggState) && activityStore.shouldShowTabBadge(aggState)
    const projName = projectBaseName(liveCwd)
    const liveStatusText = primarySession
      ? sessionLiveStatusLabel(primarySession, aggState)
      : ''
    const oscNote = (primaryAct?.msg || primaryAct?.title || '').trim()

    // Line 2: Human-first live status badge + project/node/OSC 7501 note (NEVER raw internal `kore-*`/`t-*` IDs)
    const subParts: string[] = []
    if (liveStatusText) subParts.push(liveStatusText)
    if (oscNote) subParts.push(oscNote)
    else if (opts.showProjectMeta && projName && projName !== title) subParts.push(projName)
    if (opts.showNodeMeta && nodeIps.length > 1 && nLabel) subParts.push(nLabel)

    const tooltipText = [
      title,
      liveStatusText,
      nLabel || '本机',
      liveCwd,
      isMultiPane ? `${panes.length} 分屏组合` : '',
      primarySession ? `(${primarySession.name})` : '',
    ]
      .filter(Boolean)
      .join(' · ')

    return (
      <div
        key={menuId}
        data-workspace-row={ws.id}
        data-active-workspace={isActive ? 'true' : undefined}
        data-menu-open={menuOpen ? 'true' : undefined}
        className={cn(
          'group relative flex items-start rounded-[8px] transition-colors',
          isActive
            ? 'bg-[var(--onyx-selected)] text-foreground font-medium'
            : menuOpen
              ? 'bg-[var(--onyx-selected)]/75 text-foreground'
              : 'text-foreground/78 hover:bg-[var(--onyx-selected)]/65 hover:text-foreground',
          (hostPaused || hostUnreachable) && 'opacity-60',
        )}
      >
        <button
          type="button"
          onClick={() => selectWorkspace(ws)}
          title={tooltipText}
          className={cn(
            'flex min-w-0 flex-1 cursor-pointer items-start gap-2 rounded-[8px] pr-2 text-left',
            mobileHome ? 'min-h-[46px] py-2 text-[14.5px]' : 'min-h-[38px] py-1.5 text-[13px]',
            opts.indent ? (mobileHome ? 'pl-6' : 'pl-5') : 'pl-2.5',
          )}
        >
        <span className="relative mt-[2px] flex size-[18px] shrink-0 items-center justify-center">
          {altHeld && wsIndex >= 0 && wsIndex < 9 ? (
            <kbd className="inline-flex size-4 items-center justify-center rounded border border-foreground/30 bg-foreground text-background font-mono text-[10px] font-bold leading-none shadow-xs">
              {wsIndex + 1}
            </kbd>
          ) : showPrimaryProgress && aggProgress ? (
            <ProgressPie
              progress={aggProgress.progress}
              size={15}
              color={aggProgress.state === 'blocked' ? 'var(--st-waiting)' : 'var(--st-busy)'}
            />
          ) : isMultiPane ? (
            <Layers
              className={cn(
                'size-3.5 transition-colors',
                isActive ? 'text-foreground/80' : 'text-muted-foreground/55',
              )}
            />
          ) : primaryProgram ? (
            <ProgramIcon program={primaryProgram} size="xs" />
          ) : primaryTab?.kind === 'chat' ? (
            <MessageSquare
              className={cn(
                'size-3.5 transition-colors',
                isActive ? 'text-foreground/80' : 'text-muted-foreground/55',
              )}
            />
          ) : primaryTab?.kind === 'files' ? (
            <Folder
              className={cn(
                'size-3.5 transition-colors',
                isActive ? 'text-foreground/80' : 'text-muted-foreground/55',
              )}
            />
          ) : primaryTab?.kind === 'browser' ? (
            <Globe
              className={cn(
                'size-3.5 transition-colors',
                isActive ? 'text-foreground/80' : 'text-muted-foreground/55',
              )}
            />
          ) : (
            <Terminal
              className={cn(
                'size-3.5 transition-colors',
                isActive ? 'text-foreground/80' : 'text-muted-foreground/55',
              )}
            />
          )}
          {showAggStatusDot && !showPrimaryProgress && !(altHeld && wsIndex >= 0 && wsIndex < 9) && (
            <span className="bg-[var(--worktree-sidebar)] absolute -right-0.5 -bottom-0.5 flex items-center justify-center rounded-full p-[1px]">
              <StatusDot state={aggState!} className="size-1.5" />
            </span>
          )}
        </span>

        <div className="flex min-w-0 flex-1 flex-col gap-0.5">
          <div className="flex items-center gap-1.5">
            <span className="min-w-0 truncate leading-4.5">{title}</span>
            {hostPaused ? (
              <span className="shrink-0 rounded-full bg-[var(--warn-bg)] px-1.5 py-0.2 text-[9.5px] font-normal text-[var(--warn)]">
                已暂停
              </span>
            ) : hostUnreachable ? (
              <span className="shrink-0 rounded-full bg-[var(--bad-bg)] px-1.5 py-0.2 text-[9.5px] font-normal text-[var(--bad)]">
                离线
              </span>
            ) : null}
            {isUnread && (
              <span
                className="size-1.5 shrink-0 rounded-full bg-[var(--st-done)]"
                title="未读"
                aria-label="未读"
              />
            )}
            {isMuted && <BellOff className="size-2.5 shrink-0 text-muted-foreground/70" />}
            {opts.showNodeMeta && nodeIps.length > 1 && nColor && (
              <span
                className="size-1.5 shrink-0 rounded-full opacity-75"
                style={{ background: nColor }}
                title={nLabel}
                aria-hidden
              />
            )}
          </div>

          {isMultiPane ? (
            <div className="flex flex-wrap items-center gap-1 pr-7">
              {panes.map((t, idx) => renderPaneChip(t, idx === 0))}
            </div>
          ) : (
            subParts.length > 0 && (
              <span className="text-muted-foreground/75 truncate text-[10.5px] leading-3.5">
                {subParts.join(' · ')}
              </span>
            )
          )}
        </div>

        {/* Quiet right indicator: pane count when grouped */}
        {isMultiPane && (
          <span
            data-menu-open={menuOpen ? 'true' : undefined}
            className="text-muted-foreground/55 pointer-events-none mt-0.5 flex shrink-0 items-center gap-1 font-mono text-[10.5px] tracking-tight transition-opacity duration-100 group-hover:opacity-0 group-focus-within:opacity-0 data-[menu-open=true]:opacity-0 touch:opacity-0"
          >
            <span className="rounded-full bg-foreground/[0.06] px-1.5 py-0.5 text-[10px]">
              {panes.length}分屏
            </span>
          </span>
        )}
        </button>

        {/* Workspace context menu (sibling to row button for valid WCAG 4.1.2 interactive semantics) */}
        <DropdownMenu
          open={menuOpen}
          onOpenChange={(open) => setOpenMenuKey(open ? menuId : null)}
        >
          <DropdownMenuTrigger asChild>
            <button
              type="button"
              aria-label="更多操作"
              data-menu-open={menuOpen ? 'true' : undefined}
              onClick={(e) => e.stopPropagation()}
              onPointerDown={(e) => e.stopPropagation()}
              className="text-muted-foreground hover:bg-foreground/10 hover:text-foreground absolute top-1.5 right-1.5 flex size-6 items-center justify-center rounded-md opacity-0 transition-opacity duration-100 group-hover:opacity-100 group-focus-within:opacity-100 data-[menu-open=true]:opacity-100 touch:opacity-100"
            >
              <MoreHorizontal className="size-3.5" />
            </button>
          </DropdownMenuTrigger>
          <DropdownMenuContent
            align="end"
            sideOffset={4}
            className="w-48"
            onClick={(e) => e.stopPropagation()}
          >
            <DropdownMenuItem onSelect={() => paneStore.togglePinWorkspace(ws.id)}>
              {ws.pinned ? <PinOff className="size-3.5" /> : <Pin className="size-3.5" />}
              {ws.pinned ? '取消置顶工作区' : '置顶工作区'}
            </DropdownMenuItem>
            {!mobile && (
              <DropdownMenuItem onSelect={() => addSplitTerminalToWorkspace(ws)}>
                <Columns2 className="size-3.5" /> 右侧新开终端
              </DropdownMenuItem>
            )}
            {ws.node_ip && (
              <DropdownMenuItem
                onSelect={() => {
                  paneStore.activateWorkspace(ws.id)
                  openFilesAt(ws.node_ip, ws.cwd, !mobile)
                }}
              >
                <FolderOpen className="size-3.5" /> 浏览项目文件
              </DropdownMenuItem>
            )}
            {primarySession && (
              <>
                <DropdownMenuSeparator />
                <DropdownMenuItem
                  onSelect={() =>
                    setUi({
                      rename: {
                        kind: 'session',
                        key: sessKey(primarySession),
                        current: labels.sessions[sessKey(primarySession)]?.name || '',
                        placeholder: primarySession.name,
                      },
                    })
                  }
                >
                  <Pencil className="size-3.5" /> 重命名
                </DropdownMenuItem>
              </>
            )}
            {hostPaused && ws.node_ip && (
              <>
                <DropdownMenuSeparator />
                <DropdownMenuItem onSelect={() => resumeHost(ws.node_ip)}>
                  <Play className="size-3.5" /> 恢复主机连接
                </DropdownMenuItem>
              </>
            )}
            <DropdownMenuSeparator />
            <DropdownMenuItem
              onSelect={() => {
                window.dispatchEvent(
                  new CustomEvent('kore:request-close-workspace', {
                    detail: { workspaceId: ws.id },
                  }),
                )
              }}
            >
              <X className="size-3.5" /> 从侧栏移除工作区
            </DropdownMenuItem>
            {primarySession && (
              <DropdownMenuItem
                variant="destructive"
                onSelect={() =>
                  setKillTarget({
                    session: primarySession,
                    displayName: sessName(primarySession, labels, prefix),
                  })
                }
              >
                <Trash2 className="size-3.5" /> 结束会话
              </DropdownMenuItem>
            )}
          </DropdownMenuContent>
        </DropdownMenu>
      </div>
    )
  }

  const renderFloatingRow = (
    flt: FloatingPaneItem,
    opts: { scopeId: string; indent?: boolean },
  ) => {
    const tab = flt.tab
    const isSession = tab.kind === 'chat' || tab.kind === 'terminal'
    const key = isSession ? `${tab.node_ip}/${tab.name}` : ''
    const sess = key ? sessionByKey.get(key) : undefined
    const title = sess
      ? sessionDisplayTitle(sess, labels.sessions[key]?.name)
      : tabTitle(tab, labels, prefix)
    const rec = key ? act.bySession[key]?.[0] ?? null : null
    const st =
      activityToSignalState(rec?.state) ||
      (sess ? effectiveState(sess, visible, fetchedAt) : undefined)
    const showProgress =
      typeof rec?.progress === 'number' &&
      (rec.state === 'working' || rec.state === 'blocked') &&
      activityStore.shouldShowTabBadge(rec.state)
    const showDot = isSignalState(st) && activityStore.shouldShowTabBadge(st)
    const prog = sess
      ? effectiveSessionProgram(sess, rec?.app)
      : rec?.app || (isSession ? tab.provider : '') || ''
    const liveStatus = sess ? sessionLiveStatusLabel(sess, st) : ''
    const oscNote = (rec?.msg || rec?.title || '').trim()
    const subText = [liveStatus, oscNote].filter(Boolean).join(' · ')
    const menuId = `${opts.scopeId}:flt:${flt.id}`
    const menuOpen = openMenuKey === menuId

    return (
      <div
        key={menuId}
        data-workspace-row={`flt:${flt.id}`}
        data-floating-row="true"
        data-menu-open={menuOpen ? 'true' : undefined}
        className={cn(
          'group relative flex items-start rounded-[8px] transition-colors',
          menuOpen
            ? 'bg-[var(--onyx-selected)]/75 text-foreground'
            : 'text-foreground/78 hover:bg-[var(--onyx-selected)]/65 hover:text-foreground',
        )}
      >
        <button
          type="button"
          onClick={() => {
            paneStore.bringFloatingToFront(flt.id)
            onAfterSelect?.()
          }}
          title={`${title} · 悬浮窗${flt.minimized ? '（已最小化，点击展开）' : '（点击聚焦）'}${isSession ? ` · (${tab.name})` : ''}`}
          className={cn(
            'flex min-w-0 flex-1 cursor-pointer items-start gap-2 rounded-[8px] pr-2 text-left',
            mobileHome ? 'min-h-[46px] py-2 text-[14.5px]' : 'min-h-[38px] py-1.5 text-[13px]',
            opts.indent ? (mobileHome ? 'pl-6' : 'pl-5') : 'pl-2.5',
          )}
        >
          <span className="relative mt-[2px] flex size-[18px] shrink-0 items-center justify-center">
            {showProgress && rec ? (
              <ProgressPie
                progress={rec.progress!}
                size={15}
                color={rec.state === 'blocked' ? 'var(--st-waiting)' : 'var(--st-busy)'}
              />
            ) : prog ? (
              <ProgramIcon program={prog} size="xs" />
            ) : (
              <PictureInPicture2 className="size-3.5 text-muted-foreground/70" />
            )}
            {showDot && !showProgress && (
              <span className="bg-[var(--worktree-sidebar)] absolute -right-0.5 -bottom-0.5 flex items-center justify-center rounded-full p-[1px]">
                <StatusDot state={st!} className="size-1.5" />
              </span>
            )}
          </span>
          <div className="flex min-w-0 flex-1 flex-col gap-0.5">
            <div className="flex items-center gap-1.5">
              <span className="min-w-0 truncate leading-4.5">{title}</span>
              <span className="inline-flex shrink-0 items-center gap-0.5 rounded-full bg-foreground/[0.07] px-1.5 py-0.2 text-[9.5px] font-medium text-muted-foreground">
                <PictureInPicture2 className="size-2.5" />
                <span>{flt.minimized ? '已最小化' : '悬浮'}</span>
              </span>
            </div>
            {subText && (
              <span className="text-muted-foreground/75 truncate text-[10.5px] leading-3.5">
                {subText}
              </span>
            )}
          </div>
        </button>

        <DropdownMenu
          open={menuOpen}
          onOpenChange={(open) => setOpenMenuKey(open ? menuId : null)}
        >
          <DropdownMenuTrigger asChild>
            <button
              type="button"
              aria-label="悬浮窗操作"
              data-menu-open={menuOpen ? 'true' : undefined}
              onClick={(e) => e.stopPropagation()}
              onPointerDown={(e) => e.stopPropagation()}
              className="text-muted-foreground hover:bg-foreground/10 hover:text-foreground absolute top-1.5 right-1.5 flex size-6 items-center justify-center rounded-md opacity-0 transition-opacity duration-100 group-hover:opacity-100 group-focus-within:opacity-100 data-[menu-open=true]:opacity-100 touch:opacity-100"
            >
              <MoreHorizontal className="size-3.5" />
            </button>
          </DropdownMenuTrigger>
          <DropdownMenuContent align="end" sideOffset={4} className="w-44" onClick={(e) => e.stopPropagation()}>
            <DropdownMenuItem onSelect={() => paneStore.dockFloatingPane(flt.id)}>
              <Columns2 className="size-3.5" /> 停靠回工作区
            </DropdownMenuItem>
            <DropdownMenuItem onSelect={() => paneStore.toggleMinimizeFloatingPane(flt.id)}>
              {flt.minimized ? <Maximize2 className="size-3.5" /> : <Minimize2 className="size-3.5" />}
              {flt.minimized ? '展开悬浮窗' : '最小化悬浮窗'}
            </DropdownMenuItem>
            <DropdownMenuSeparator />
            <DropdownMenuItem variant="destructive" onSelect={() => paneStore.closeFloatingPane(flt.id)}>
              <X className="size-3.5" /> 关闭悬浮窗
            </DropdownMenuItem>
          </DropdownMenuContent>
        </DropdownMenu>
      </div>
    )
  }

  const sharedDialogs = (
    <>
      <AddProjectDialog open={addProjOpen} onOpenChange={setAddProjOpen} roster={roster} />

      {/* Kill confirmation modal */}
      <Dialog open={!!killTarget} onOpenChange={(v) => !v && !killing && setKillTarget(null)}>
        <DialogContent className="sm:max-w-[400px]">
          <DialogHeader>
            <DialogTitle>结束会话「{killTarget?.displayName}」？</DialogTitle>
            <DialogDescription>
              {killTarget ? sessionStopConfirmText(killTarget.session.runtime) : ''}
            </DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <Button variant="ghost" disabled={killing} onClick={() => setKillTarget(null)}>
              取消
            </Button>
            <Button variant="destructive" disabled={killing} onClick={confirmKill}>
              {killing ? '结束中…' : '结束会话'}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </>
  )

  // REX-42: Horizontal toolbar layout when docked to 'top' or 'bottom'
  if (isHorizontal) {
    const tipSide = effectiveDock === 'top' ? 'bottom' : 'top'
    return (
      <>
        <aside
          aria-label="工作区标签栏"
          className={cn(
            'bg-[var(--worktree-sidebar)] flex h-11 w-full shrink-0 items-center gap-2 px-3 select-none',
            effectiveDock === 'top' ? 'border-b border-border/50' : 'border-t border-border/50',
          )}
        >
          <div className="flex shrink-0 items-center gap-2">
            <BrandMark animate="hover" className="size-4 shrink-0 text-[var(--claude)]" />
            <span className="font-mono text-[13px] font-semibold text-foreground">kore</span>
          </div>

          <button
            type="button"
            onClick={() => paneStore.setMainMode(pane.mainMode === 'overview' ? 'workbench' : 'overview')}
            className={cn(
              'inline-flex h-7 shrink-0 items-center gap-1.5 rounded-full px-2.5 text-xs transition-colors',
              pane.mainMode === 'overview'
                ? 'bg-[var(--onyx-selected)] text-foreground font-medium'
                : 'text-muted-foreground hover:bg-[var(--onyx-selected)]/65 hover:text-foreground',
            )}
          >
            <LayoutGrid className="size-3.5" />
            <span>总览</span>
            {(needsYou || doneSomewhere) && (
              <span
                className={cn('size-1.5 shrink-0 rounded-full', needsYou && 'kore-blink')}
                style={{ background: needsYou ? 'var(--st-waiting)' : 'var(--st-done)' }}
                aria-label={needsYou ? '有会话需要你处理' : '有会话刚完成'}
              />
            )}
            <span className="text-muted-foreground/65 font-mono text-[10.5px] tabular-nums">
              {totalSessions}
            </span>
          </button>

          {/* Scrollable horizontal workspace & floating session pills (WebKit & Firefox scrollbars hidden) */}
          <div className="flex min-w-0 flex-1 items-center gap-1 overflow-x-auto [scrollbar-width:none] [&::-webkit-scrollbar]:hidden">
            {allWorkspaces.map((ws, idx) => {
              const isActive = pane.mainMode === 'workbench' && pane.activeWorkspaceId === ws.id
              const panes = workspaceOrderedTabs(ws)
              const primary =
                panes.find((t) => t.kind === 'chat') ||
                panes.find((t) => t.kind === 'terminal' && !t.ephemeral) ||
                panes[0]
              const primaryKey =
                primary && (primary.kind === 'chat' || primary.kind === 'terminal')
                  ? `${primary.node_ip}/${primary.name}`
                  : ''
              const primarySess = primaryKey ? sessionByKey.get(primaryKey) : undefined
              const title = primarySess
                ? sessionDisplayTitle(primarySess, labels.sessions[primaryKey]?.name)
                : workspaceTitle(ws, labels, prefix)
              const primaryAct = primaryKey ? act.bySession[primaryKey]?.[0] ?? null : null
              const prog = primarySess
                ? effectiveSessionProgram(primarySess, primaryAct?.app)
                : primaryAct?.app ||
                  (primary && 'provider' in primary ? primary.provider : '') ||
                  ''

              let aggState: string | undefined
              let aggProg: { progress: number; state: 'working' | 'blocked' } | null = null
              let unread = false
              for (const t of panes) {
                if (t.kind !== 'chat' && t.kind !== 'terminal') continue
                const k = `${t.node_ip}/${t.name}`
                if (act.unreadSessions.includes(k)) unread = true
                const s = sessionByKey.get(k)
                const rec = act.bySession[k]?.[0] ?? null
                const candidates = [
                  s ? effectiveState(s, visible, fetchedAt) : undefined,
                  activityToSignalState(rec?.state),
                ].filter((x): x is string => Boolean(x))
                for (const st of candidates) {
                  if (!aggState || stateRank(st) < stateRank(aggState)) aggState = st
                }
                if (
                  !aggProg &&
                  typeof rec?.progress === 'number' &&
                  (rec.state === 'working' || rec.state === 'blocked') &&
                  activityStore.shouldShowTabBadge(rec.state)
                ) {
                  aggProg = { progress: rec.progress, state: rec.state }
                }
              }
              const showHorizDot = isSignalState(aggState) && activityStore.shouldShowTabBadge(aggState)

              return (
                <button
                  key={ws.id}
                  type="button"
                  onClick={() => selectWorkspace(ws)}
                  className={cn(
                    'inline-flex h-7 max-w-[180px] shrink-0 items-center gap-1.5 rounded-full px-2.5 text-xs transition-colors',
                    isActive
                      ? 'bg-[var(--onyx-selected)] text-foreground font-medium ring-1 ring-foreground/[0.08]'
                      : 'text-foreground/75 hover:bg-[var(--onyx-selected)]/60 hover:text-foreground',
                    ws.node_ip && (pausedSet.has(ws.node_ip) || unreachableSet.has(ws.node_ip)) && 'opacity-60',
                  )}
                >
                  {altHeld && idx < 9 ? (
                    <kbd className="inline-flex size-4 items-center justify-center rounded bg-foreground text-background font-mono text-[10px] font-bold">
                      {idx + 1}
                    </kbd>
                  ) : aggProg ? (
                    <ProgressPie
                      progress={aggProg.progress}
                      size={13}
                      color={aggProg.state === 'blocked' ? 'var(--st-waiting)' : 'var(--st-busy)'}
                    />
                  ) : (
                    <span className="relative flex shrink-0 items-center justify-center">
                      {prog ? (
                        <ProgramIcon program={prog} size="xs" />
                      ) : (
                        <Terminal className="size-3 text-muted-foreground" />
                      )}
                      {showHorizDot && (
                        <span className="bg-[var(--worktree-sidebar)] absolute -right-0.5 -bottom-0.5 flex items-center justify-center rounded-full p-[1px]">
                          <StatusDot state={aggState!} className="size-1.5" />
                        </span>
                      )}
                    </span>
                  )}
                  <span className="truncate">{title}</span>
                  {unread && <span className="size-1.5 shrink-0 rounded-full bg-[var(--st-done)]" />}
                </button>
              )
            })}

            {pane.floatingPanes.map((flt) => {
              const tab = flt.tab
              const key =
                tab.kind === 'chat' || tab.kind === 'terminal' ? `${tab.node_ip}/${tab.name}` : ''
              const sess = key ? sessionByKey.get(key) : undefined
              const title = sess
                ? sessionDisplayTitle(sess, labels.sessions[key]?.name)
                : tabTitle(tab, labels, prefix)
              const rec = key ? act.bySession[key]?.[0] ?? null : null
              const st =
                activityToSignalState(rec?.state) ||
                (sess ? effectiveState(sess, visible, fetchedAt) : undefined)
              const showProgress =
                typeof rec?.progress === 'number' &&
                (rec.state === 'working' || rec.state === 'blocked') &&
                activityStore.shouldShowTabBadge(rec.state)
              const showDot = isSignalState(st) && activityStore.shouldShowTabBadge(st)
              return (
                <button
                  key={`flt:${flt.id}`}
                  type="button"
                  onClick={() => paneStore.bringFloatingToFront(flt.id)}
                  title={`${title} · 悬浮窗`}
                  className="text-foreground/75 hover:bg-[var(--onyx-selected)]/60 hover:text-foreground inline-flex h-7 max-w-[180px] shrink-0 items-center gap-1.5 rounded-full border border-border/50 px-2.5 text-xs transition-colors"
                >
                  {showProgress && rec ? (
                    <ProgressPie
                      progress={rec.progress!}
                      size={13}
                      color={rec.state === 'blocked' ? 'var(--st-waiting)' : 'var(--st-busy)'}
                    />
                  ) : showDot ? (
                    <StatusDot state={st!} />
                  ) : (
                    <PictureInPicture2 className="size-3 shrink-0 text-muted-foreground" />
                  )}
                  <span className="truncate">{title}</span>
                </button>
              )
            })}
          </div>

          {/* Right utility actions (uniform size-7 icons + Search + Collapse + normalized Settings) */}
          <div className="flex shrink-0 items-center gap-1">
            <Hint label="命令面板 / 搜索" shortcut={kbPalette || undefined} side={tipSide}>
              <button
                type="button"
                onClick={() => openCommandPalette('all')}
                aria-label="搜索或打开命令面板"
                className="text-muted-foreground hover:bg-[var(--worktree-sidebar-accent)] hover:text-foreground inline-flex h-7 items-center gap-1 rounded-full px-2 text-xs transition-colors"
              >
                <Search className="size-3.5" />
                {kbPalette && (
                  <span className="hidden font-mono text-[10px] opacity-75 lg:inline">{kbPalette}</span>
                )}
              </button>
            </Hint>
            {onOpenActivity && (
              <Hint label="Activity Mode" shortcut={kbActivity || undefined} side={tipSide}>
                <button
                  type="button"
                  onClick={onOpenActivity}
                  aria-label="Activity Mode"
                  className="text-muted-foreground hover:bg-[var(--worktree-sidebar-accent)] hover:text-foreground relative flex h-7 items-center gap-1 rounded-full px-2 text-xs transition-colors"
                >
                  <Sparkles className="size-3.5 text-[var(--claude)]" />
                  {act.attentionCount > 0 && (
                    <span className="rounded-full bg-[var(--claude)] px-1.5 py-0.2 font-mono text-[10px] font-semibold text-background">
                      {act.attentionCount}
                    </span>
                  )}
                </button>
              </Hint>
            )}
            {onOpenHostManager && (
              <Hint label="主机与隧道" side={tipSide}>
                <button
                  type="button"
                  onClick={onOpenHostManager}
                  aria-label="主机与隧道管理"
                  className="text-muted-foreground hover:bg-[var(--worktree-sidebar-accent)] hover:text-foreground flex size-7 items-center justify-center rounded-full"
                >
                  <Server className="size-3.5" />
                </button>
              </Hint>
            )}
            <Hint label="切换停靠方位" shortcut={kbCycleDock || undefined} side={tipSide}>
              <button
                type="button"
                onClick={() => paneStore.cycleDockPosition()}
                aria-label="切换工作区栏方位"
                className="text-muted-foreground hover:bg-[var(--worktree-sidebar-accent)] hover:text-foreground flex size-7 items-center justify-center rounded-full"
              >
                <PanelTop className="size-3.5" />
              </button>
            </Hint>
            <NewTabPopover
              activeTab={paneStore.activeTab()}
              asNewWorkspace
              align="end"
              hint="新建终端 / 会话"
              hintSide={tipSide}
              trigger={
                <button
                  type="button"
                  data-new-tab-trigger=""
                  aria-label="新建终端或会话"
                  className="text-muted-foreground hover:bg-[var(--worktree-sidebar-accent)] hover:text-foreground flex size-7 items-center justify-center rounded-full"
                >
                  <Plus className="size-3.5" />
                </button>
              }
            />
            <span className="inline-flex items-center [&_button]:size-7 [&_button]:rounded-full [&_svg]:size-3.5">
              <SettingsMenu placement="topbar" />
            </span>
            <Hint label={collapseLabel} shortcut={kbToggleSidebar || undefined} side={tipSide}>
              <button
                type="button"
                onClick={() => paneStore.setLeftOpen(false)}
                aria-label={collapseLabel}
                className="text-muted-foreground hover:bg-[var(--worktree-sidebar-accent)] hover:text-foreground flex size-7 items-center justify-center rounded-full"
              >
                <CollapseIcon className="size-3.5" />
              </button>
            </Hint>
          </div>
        </aside>
        {sharedDialogs}
      </>
    )
  }

  return (
    <aside
      aria-label="工作区与项目列表"
      style={mobile ? undefined : { width: Math.max(MIN_W, Math.min(MAX_W, pane.leftWidth)) }}
      className={cn(
        'relative flex shrink-0 flex-col select-none',
        mobileHome
          ? 'bg-[var(--app-canvas)] h-full w-full'
          : mobile
            ? 'bg-[var(--worktree-sidebar)] border-[var(--worktree-sidebar-border)] h-full w-full border-r'
            : 'bg-[var(--worktree-sidebar)] h-full',
      )}
    >
      {/* Top brand bar — mobileHome shows unified [Brand] [项目 | 总览] [↻] [+] bar */}
      {mobileHome ? (
        <header className="safe-top border-border/40 bg-[var(--app-canvas)] flex min-h-[52px] shrink-0 items-center gap-2 border-b px-3.5">
          <div className="flex items-center gap-1.5">
            <BrandMark animate="hover" className="size-5 shrink-0 text-[var(--claude)]" />
          </div>

          <Segmented<'projects' | 'overview'>
            size="sm"
            ariaLabel="切换首页视图"
            value="projects"
            onChange={(v) => {
              if (v === 'overview') onOpenOverview?.()
            }}
            options={[
              {
                value: 'projects',
                label: (
                  <span className="inline-flex items-center gap-1">
                    <Folder className="size-3.5" />
                    <span>项目</span>
                  </span>
                ),
              },
              {
                value: 'overview',
                label: (
                  <span className="inline-flex items-center gap-1.5">
                    <LayoutGrid className="size-3.5" />
                    <span>总览</span>
                    {(needsYou || doneSomewhere) && (
                      <span
                        className={cn('size-1.5 shrink-0 rounded-full', needsYou && 'kore-blink')}
                        style={{ background: needsYou ? 'var(--st-waiting)' : 'var(--st-done)' }}
                        aria-hidden
                      />
                    )}
                  </span>
                ),
              },
            ]}
          />

          <div className="ml-auto flex items-center gap-0.5">
            <button
              type="button"
              onClick={refresh}
              disabled={refreshing}
              aria-label="刷新"
              className="text-muted-foreground hover:bg-accent hover:text-foreground flex size-9 items-center justify-center rounded-xl transition-colors disabled:opacity-50"
            >
              <RefreshCw className={cn('size-[18px]', refreshing && 'animate-spin')} strokeWidth={1.85} />
            </button>
            <NewTabPopover
              activeTab={paneStore.activeTab()}
              asNewWorkspace
              align="end"
              onAfterAction={mobile ? onAfterSelect : undefined}
              trigger={
                <button
                  type="button"
                  data-new-tab-trigger=""
                  aria-label="新建终端或会话"
                  className="text-muted-foreground hover:bg-accent hover:text-foreground flex size-9 items-center justify-center rounded-xl transition-colors"
                >
                  <Plus className="size-[18px]" strokeWidth={1.85} />
                </button>
              }
            />
          </div>
        </header>
      ) : (
        <div className="flex h-[var(--chrome-header-h)] shrink-0 items-center justify-between px-3">
          <div className="flex items-center gap-2">
            <BrandMark animate="hover" className="size-4 shrink-0 text-[var(--claude)]" />
            <span className="text-foreground font-mono text-[14px] font-semibold tracking-tight">kore</span>
          </div>
          {!mobile && (
            <div className="flex items-center gap-0.5">
              <Hint label="切换停靠方位" shortcut={kbCycleDock || undefined} side="bottom">
                <button
                  type="button"
                  onClick={() => paneStore.cycleDockPosition()}
                  aria-label="切换停靠方位"
                  className="text-muted-foreground hover:bg-[var(--worktree-sidebar-accent)] hover:text-foreground flex size-7 items-center justify-center rounded-lg transition-colors"
                >
                  <PanelTop className="size-3.5" />
                </button>
              </Hint>
              <Hint label={collapseLabel} shortcut={kbToggleSidebar || undefined} side="bottom">
                <button
                  type="button"
                  onClick={() => paneStore.setLeftOpen(false)}
                  aria-label={collapseLabel}
                  className="text-muted-foreground hover:bg-[var(--worktree-sidebar-accent)] hover:text-foreground flex size-7 items-center justify-center rounded-lg transition-colors"
                >
                  <CollapseIcon className="size-4" />
                </button>
              </Hint>
            </div>
          )}
        </div>
      )}

      {/* Error status strip */}
      {error && (
        <div
          role="alert"
          className="bg-[var(--bad-bg)] text-[var(--bad)] border-[var(--bad)]/20 flex shrink-0 items-center gap-2 border-b px-3 py-2 text-xs"
        >
          <span className="min-w-0 flex-1 truncate" title={error}>
            {error}
          </span>
          <button
            type="button"
            onClick={refresh}
            disabled={refreshing}
            className="border-[var(--bad)]/30 hover:bg-[var(--bad)]/10 shrink-0 rounded border px-2 py-0.5 text-xs font-medium transition-colors disabled:opacity-50"
          >
            重试
          </button>
        </div>
      )}

      {/* Compact single-row Search + New Session bar, followed by Overview (non-mobileHome) & Grouping */}
      <div className={cn('flex shrink-0 flex-col gap-2 pb-2', mobileHome ? 'px-3.5 pt-2.5' : 'px-2 pt-1 gap-1.5')}>
        <div className="flex items-center gap-1.5">
          <div
            className={cn(
              'bg-foreground/[0.04] hover:bg-foreground/[0.06] focus-within:bg-foreground/[0.065] focus-within:border-border/80 relative flex min-w-0 flex-1 items-center gap-1.5 rounded-full border border-transparent px-3 transition-colors',
              mobileHome ? 'h-9' : 'h-8 px-2.5',
            )}
          >
            <Search className="text-muted-foreground/60 size-3.5 shrink-0" />
            <input
              value={filter}
              onChange={(e) => setFilter(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === 'Escape' && filter) {
                  e.preventDefault()
                  e.stopPropagation()
                  setFilter('')
                }
              }}
              placeholder="搜索项目或工作区…"
              aria-label="筛选工作区"
              className="text-foreground placeholder:text-muted-foreground/60 min-w-0 flex-1 bg-transparent text-[16px] sm:text-[12.5px] outline-none"
            />
            {filter ? (
              <button
                type="button"
                onClick={() => setFilter('')}
                aria-label="清除筛选"
                className="text-muted-foreground hover:text-foreground flex size-4 shrink-0 items-center justify-center rounded-full"
              >
                <X className="size-3" />
              </button>
            ) : (
              !mobileHome && (
                <Hint label="命令面板" shortcut={kbPalette || undefined} side="bottom">
                  <button
                    type="button"
                    onClick={() => openCommandPalette('all')}
                    aria-label="打开命令面板"
                    className="bg-foreground/[0.06] text-muted-foreground/75 hover:bg-foreground/[0.12] hover:text-foreground inline-flex h-[18px] shrink-0 items-center rounded-full px-1.5 font-mono text-[10px] leading-none transition-colors"
                  >
                    {kbPalette || 'Search'}
                  </button>
                </Hint>
              )
            )}
          </div>

          {!mobileHome && (
            <NewTabPopover
              activeTab={paneStore.activeTab()}
              asNewWorkspace
              align={effectiveDock === 'right' ? 'end' : 'start'}
              hint="新建终端 / 会话"
              hintSide="bottom"
              onAfterAction={mobile ? onAfterSelect : undefined}
              trigger={
                <button
                  type="button"
                  data-new-tab-trigger=""
                  aria-label="新建终端或会话"
                  className="bg-white/90 hover:bg-white dark:bg-white/[0.07] dark:hover:bg-white/[0.13] text-foreground border-black/[0.08] dark:border-white/[0.08] flex size-8 shrink-0 items-center justify-center rounded-full border shadow-2xs dark:shadow-none transition-colors"
                >
                  <Plus className="size-3.5" />
                </button>
              }
            />
          )}
        </div>

        {!mobileHome && (
          <div className="flex items-center gap-1">
            <button
              type="button"
              onClick={() => {
                if (onOpenOverview) {
                  onOpenOverview()
                } else {
                  paneStore.setMainMode(pane.mainMode === 'overview' ? 'workbench' : 'overview')
                }
                if (mobile) onAfterSelect?.()
              }}
              aria-pressed={pane.mainMode === 'overview'}
              className={cn(
                'flex h-8 min-w-0 flex-1 items-center gap-2 rounded-[8px] px-2.5 text-[13px] transition-colors',
                pane.mainMode === 'overview'
                  ? 'bg-[var(--onyx-selected)] text-foreground font-medium'
                  : 'text-muted-foreground hover:bg-[var(--onyx-selected)]/65 hover:text-foreground',
              )}
            >
              <LayoutGrid className="size-3.5 shrink-0" />
              <span>总览</span>
              <span className="ml-auto flex items-center gap-1.5">
                {(needsYou || doneSomewhere) && (
                  <span
                    className={cn('size-1.5 shrink-0 rounded-full', needsYou && 'kore-blink')}
                    style={{ background: needsYou ? 'var(--st-waiting)' : 'var(--st-done)' }}
                    aria-label={needsYou ? '有会话需要你回复' : '有会话刚完成'}
                  />
                )}
                <span className="text-muted-foreground/65 font-mono text-[11px] tabular-nums">
                  {totalSessions}
                </span>
              </span>
            </button>
            {onOpenActivity && (
              <Hint label="Activity Mode" shortcut={kbActivity || undefined} side="bottom">
                <button
                  type="button"
                  onClick={() => {
                    if (mobile) onAfterSelect?.()
                    onOpenActivity()
                  }}
                  aria-label="打开 Activity Mode"
                  className="text-muted-foreground hover:bg-[var(--onyx-selected)]/65 hover:text-foreground relative flex h-8 shrink-0 items-center gap-1 rounded-[8px] px-2 text-xs transition-colors"
                >
                  <Sparkles className="size-3.5 text-[var(--claude)]" />
                  {act.attentionCount > 0 && (
                    <span className="rounded-full bg-[var(--claude)] px-1.5 py-0.2 font-mono text-[10px] font-semibold text-background">
                      {act.attentionCount}
                    </span>
                  )}
                </button>
              </Hint>
            )}
          </div>
        )}

        {/* Compact grouping toggle (按项目 | 按机器) + machine filter + Add Project */}
        <div className="flex items-center justify-between gap-1 pt-0.5">
          <div
            role="group"
            aria-label="侧栏分组方式"
            className="inline-flex h-[26px] items-center rounded-full bg-foreground/[0.055] p-[2px] text-[11.5px] ring-1 ring-foreground/[0.06] dark:bg-white/[0.055] dark:ring-white/[0.07]"
          >
            <button
              type="button"
              aria-pressed={projState.groupMode === 'project'}
              onClick={() => projectsStore.setGroupMode('project')}
              className={cn(
                'inline-flex h-[22px] items-center rounded-full px-2.5 transition-all duration-150',
                projState.groupMode === 'project'
                  ? 'bg-background text-foreground font-medium shadow-[0_1px_2px_rgba(0,0,0,0.12)] dark:bg-white/[0.13] dark:text-zinc-50 dark:shadow-[0_1px_3px_rgba(0,0,0,0.35)]'
                  : 'text-muted-foreground/80 hover:text-foreground',
              )}
            >
              按项目
            </button>
            <button
              type="button"
              aria-pressed={projState.groupMode === 'node'}
              onClick={() => projectsStore.setGroupMode('node')}
              className={cn(
                'inline-flex h-[22px] items-center rounded-full px-2.5 transition-all duration-150',
                projState.groupMode === 'node'
                  ? 'bg-background text-foreground font-medium shadow-[0_1px_2px_rgba(0,0,0,0.12)] dark:bg-white/[0.13] dark:text-zinc-50 dark:shadow-[0_1px_3px_rgba(0,0,0,0.35)]'
                  : 'text-muted-foreground/80 hover:text-foreground',
              )}
            >
              按机器
            </button>
          </div>

          <div className="flex items-center gap-0.5">
            {nodeIps.length > 1 && (
              <DropdownMenu>
                <DropdownMenuTrigger asChild>
                  <button
                    type="button"
                    aria-label="按机器筛选"
                    className={cn(
                      'hover:bg-[var(--onyx-selected)] inline-flex h-6.5 max-w-[84px] items-center gap-1 rounded-[7px] px-1.5 text-[11px] transition-colors',
                      effectiveNodeFilter
                        ? 'bg-[var(--onyx-selected)] text-foreground font-medium'
                        : 'text-muted-foreground hover:text-foreground',
                    )}
                  >
                    {effectiveNodeFilter ? (
                      <span
                        className="size-1.5 shrink-0 rounded-full"
                        style={{ background: nodes[effectiveNodeFilter]?.color }}
                        aria-hidden
                      />
                    ) : (
                      <Server className="size-3 shrink-0 opacity-70" />
                    )}
                    <span className="truncate">
                      {effectiveNodeFilter ? nodeName(effectiveNodeFilter, nodes, labels) : '全部机器'}
                    </span>
                  </button>
                </DropdownMenuTrigger>
                <DropdownMenuContent align="end" className="w-40">
                  <DropdownMenuItem onSelect={() => projectsStore.setNodeFilter('')}>
                    全部机器 ({allWorkspaces.length})
                  </DropdownMenuItem>
                  <DropdownMenuSeparator />
                  {nodeIps.map((ip) => (
                    <DropdownMenuItem key={ip} onSelect={() => projectsStore.setNodeFilter(ip)}>
                      <span
                        className="size-2 shrink-0 rounded-full"
                        style={{ background: nodes[ip]?.color }}
                        aria-hidden
                      />
                      <span className="truncate">{nodeName(ip, nodes, labels)}</span>
                    </DropdownMenuItem>
                  ))}
                </DropdownMenuContent>
              </DropdownMenu>
            )}

            <Hint label="添加项目" side="bottom">
              <button
                type="button"
                aria-label="添加项目"
                onClick={() => setAddProjOpen(true)}
                className="text-muted-foreground hover:bg-[var(--onyx-selected)] hover:text-foreground flex size-6.5 items-center justify-center rounded-full transition-colors"
              >
                <FolderPlus className="size-3.5" />
              </button>
            </Hint>
          </div>
        </div>
      </div>

      {/* Scrollable Pinned Workspaces + Projects / Machines Workspaces list */}
      <div className={cn('scrollbar-sleek min-h-0 flex-1 overflow-y-auto pb-2', mobileHome ? 'px-3.5' : 'px-2')}>
        {loading && !roster ? (
          <div className="flex flex-col gap-1.5 px-1 pt-1" aria-busy="true" aria-label="正在加载工作区列表">
            {[
              { title: 'w-28', sub: 'w-20' },
              { title: 'w-24', sub: 'w-24' },
              { title: 'w-32', sub: 'w-16' },
            ].map((sk, idx) => (
              <div
                key={idx}
                className="flex min-h-10 animate-pulse items-center gap-2 rounded-md px-2 py-1"
              >
                <span className="bg-foreground/10 size-2 shrink-0 rounded-full" />
                <div className="flex min-w-0 flex-1 flex-col gap-1.5">
                  <span className={cn('bg-foreground/10 h-2.5 rounded', sk.title)} />
                  <span className={cn('bg-foreground/[0.06] h-2 rounded', sk.sub)} />
                </div>
              </div>
            ))}
          </div>
        ) : allWorkspaces.length === 0 && pane.floatingPanes.length === 0 && projState.savedProjects.length === 0 ? (
          <div className="flex flex-col items-center gap-2 px-3 py-8 text-center">
            <div className="text-muted-foreground text-xs">暂无活跃工作区</div>
            <div className="flex items-center gap-1.5">
              <NewTabPopover
                activeTab={paneStore.activeTab()}
                asNewWorkspace
                align="center"
                onAfterAction={mobile ? onAfterSelect : undefined}
                trigger={
                  <Button size="sm" className="h-7 text-xs" data-new-tab-trigger="">
                    <Plus className="size-3.5" />
                    新建终端
                  </Button>
                }
              />
              <Button
                size="sm"
                variant="outline"
                className="h-7 text-xs"
                onClick={() => {
                  if (onOpenOverview) onOpenOverview()
                  else paneStore.setMainMode('overview')
                }}
              >
                去总览
              </Button>
            </div>
          </div>
        ) : (
          <div className="flex flex-col gap-3">
            {/* Paused hosts quick-resume bar */}
            {pane.pausedHosts.length > 0 && (
              <div className="flex flex-col gap-1 rounded-[10px] border border-[var(--warn)]/30 bg-[var(--warn-bg)]/60 px-2.5 py-2">
                <div className="flex items-center gap-1.5 text-[11px] font-medium text-[var(--warn)]">
                  <Pause className="size-3 shrink-0" />
                  <span>已暂停主机 ({pane.pausedHosts.length})</span>
                </div>
                <div className="flex flex-col gap-1">
                  {pane.pausedHosts.map((ip) => (
                    <div key={ip} className="flex items-center justify-between gap-2 text-[11px]">
                      <span className="min-w-0 truncate text-foreground/85">
                        {nodeName(ip, nodes, labels)}
                      </span>
                      <button
                        type="button"
                        onClick={() => resumeHost(ip)}
                        className="inline-flex shrink-0 items-center gap-1 rounded-full bg-foreground/10 px-2 py-0.5 text-[10.5px] font-medium text-foreground transition-colors hover:bg-foreground/20"
                      >
                        <Play className="size-2.5" />
                        <span>恢复</span>
                      </button>
                    </div>
                  ))}
                </div>
              </div>
            )}

            {/* Pinned Workspaces */}
            {pinnedWorkspaces.length > 0 && (
              <div className="flex flex-col gap-0.5">
                <div className="text-muted-foreground/75 flex h-6 items-center gap-1.5 px-2 text-[11px] font-medium tracking-wide">
                  <Pin className="size-3 shrink-0 opacity-75" />
                  <span>置顶工作区</span>
                  <span className="text-muted-foreground/50 ml-auto font-mono text-[10.5px] tabular-nums">
                    {pinnedWorkspaces.length}
                  </span>
                </div>
                <div className="flex flex-col gap-0.5">
                  {pinnedWorkspaces.map((ws) =>
                    renderWorkspaceRow(ws, {
                      scopeId: 'pin',
                      showProjectMeta: true,
                      showNodeMeta: true,
                    }),
                  )}
                </div>
              </div>
            )}

            {/* Main list: Projects -> Workspaces (default) OR Machines -> Workspaces */}
            {projState.groupMode === 'project' ? (
              projectGroups.length === 0 ? (
                <div className="text-muted-foreground px-3 py-6 text-center text-xs">没有匹配的项目或工作区</div>
              ) : (
                projectGroups.map((proj) => {
                  const isCollapsed = !!projState.collapsed[proj.key] && !filter.trim()
                  const projMenuKey = `proj:${proj.key}`
                  const projMenuOpen = openMenuKey === projMenuKey

                  return (
                    <div key={proj.key} className="flex flex-col gap-0.5">
                      <div
                        data-menu-open={projMenuOpen ? 'true' : undefined}
                        className={cn(
                          'group/proj relative flex w-full items-center gap-1 rounded-[7px] px-1.5 transition-colors hover:bg-[var(--onyx-selected)]/55',
                          mobileHome ? 'h-9' : 'h-7',
                        )}
                      >
                        <button
                          type="button"
                          onClick={() => projectsStore.toggleCollapse(proj.key)}
                          title={`${proj.name} · ${proj.nodeLabel} · ${proj.cwd}`}
                          className={cn(
                            'text-foreground/85 hover:text-foreground flex min-w-0 flex-1 items-center gap-1.5 text-left font-medium',
                            mobileHome ? 'text-[13.5px]' : 'text-[12px]',
                          )}
                        >
                          <ChevronRight
                            className={cn(
                              'text-muted-foreground/70 size-3 shrink-0 transition-transform duration-150',
                              !isCollapsed && 'rotate-90',
                            )}
                          />
                          {proj.pinned ? (
                            <Pin className="text-[var(--claude)] size-3 shrink-0" />
                          ) : (
                            <Folder className="text-muted-foreground/75 size-3.5 shrink-0" />
                          )}
                          <span className="min-w-0 truncate">{proj.name}</span>
                          {nodeIps.length > 1 && (
                            <span className="text-muted-foreground/65 inline-flex shrink-0 items-center gap-1 rounded bg-foreground/[0.04] px-1 py-0.5 text-[10px] font-normal">
                              {proj.nodeColor && (
                                <span
                                  className="size-1.5 rounded-full"
                                  style={{ background: proj.nodeColor }}
                                  aria-hidden
                                />
                              )}
                              <span className="max-w-[54px] truncate">{proj.nodeLabel}</span>
                            </span>
                          )}
                        </button>

                        <span className="text-muted-foreground/55 pointer-events-none shrink-0 pr-1 font-mono text-[10.5px] tabular-nums transition-opacity duration-100 group-hover/proj:opacity-0 group-focus-within/proj:opacity-0 data-[menu-open=true]:opacity-0 touch:opacity-0">
                          {proj.workspaces.length + proj.floatingPanes.length}
                        </span>

                        {/* Project inline quick actions: [+ 1-click Native PTY Terminal] [···] */}
                        <div
                          data-menu-open={projMenuOpen ? 'true' : undefined}
                          className="absolute top-1/2 right-1 flex -translate-y-1/2 items-center gap-0.5 rounded-md bg-[var(--worktree-sidebar)]/95 pl-1 opacity-0 transition-opacity duration-100 group-hover/proj:opacity-100 group-focus-within/proj:opacity-100 data-[menu-open=true]:opacity-100 touch:opacity-100"
                        >
                          <Hint label="一键新建终端" side="top">
                            <button
                              type="button"
                              disabled={quickTerm.busy}
                              aria-label={`在 ${proj.name} 新建终端`}
                              onClick={(e) => {
                                e.stopPropagation()
                                spawnProjectTerminalWorkspace(proj)
                              }}
                              className="text-muted-foreground hover:bg-foreground/10 hover:text-foreground flex size-5.5 items-center justify-center rounded-md transition-colors disabled:opacity-50"
                            >
                              {quickTerm.busy ? (
                                <Loader2 className="size-3 animate-spin" />
                              ) : (
                                <Plus className="size-3.5" />
                              )}
                            </button>
                          </Hint>
                          <DropdownMenu
                            open={projMenuOpen}
                            onOpenChange={(open) => setOpenMenuKey(open ? projMenuKey : null)}
                          >
                            <DropdownMenuTrigger asChild>
                              <button
                                type="button"
                                aria-label="项目操作"
                                onClick={(e) => e.stopPropagation()}
                                className="text-muted-foreground hover:bg-foreground/10 hover:text-foreground flex size-5.5 items-center justify-center rounded-md transition-colors"
                              >
                                <MoreHorizontal className="size-3.5" />
                              </button>
                            </DropdownMenuTrigger>
                            <DropdownMenuContent align="end" sideOffset={4} className="w-48">
                              <DropdownMenuItem onSelect={() => spawnProjectTerminalWorkspace(proj)}>
                                <Terminal className="size-3.5" /> 一键新建终端
                              </DropdownMenuItem>
                              <DropdownMenuItem
                                onSelect={() => {
                                  if (mobile) onAfterSelect?.()
                                  openNewSessionDialog({
                                    node_ip: proj.node_ip,
                                    cwd: proj.cwd,
                                    provider: 'claude',
                                  })
                                }}
                              >
                                <Plus className="size-3.5" /> 高级启动（Agent / tmux）
                              </DropdownMenuItem>
                              <DropdownMenuItem onSelect={() => openFilesAt(proj.node_ip, proj.cwd)}>
                                <FolderOpen className="size-3.5" /> 浏览项目文件
                              </DropdownMenuItem>
                              <DropdownMenuSeparator />
                              <DropdownMenuItem
                                onSelect={() =>
                                  projectsStore.togglePinProject(proj.key, proj.node_ip, proj.cwd)
                                }
                              >
                                {proj.pinned ? (
                                  <PinOff className="size-3.5" />
                                ) : (
                                  <Pin className="size-3.5" />
                                )}
                                {proj.pinned ? '取消置顶项目' : '置顶项目'}
                              </DropdownMenuItem>
                              {proj.saved && proj.workspaces.length === 0 && proj.floatingPanes.length === 0 && (
                                <DropdownMenuItem
                                  variant="destructive"
                                  onSelect={() => projectsStore.removeProject(proj.key)}
                                >
                                  <Trash2 className="size-3.5" /> 移除项目
                                </DropdownMenuItem>
                              )}
                            </DropdownMenuContent>
                          </DropdownMenu>
                        </div>
                      </div>

                      {!isCollapsed && (
                        <div className="flex flex-col gap-0.5">
                          {proj.workspaces.length === 0 && proj.floatingPanes.length === 0 ? (
                            <div className="text-muted-foreground/50 flex items-center justify-between py-1 pr-2 pl-6 text-[11.5px]">
                              <span>暂无工作区</span>
                              <button
                                type="button"
                                onClick={() => spawnProjectTerminalWorkspace(proj)}
                                className="hover:text-foreground text-[11px] transition-colors"
                              >
                                + 终端
                              </button>
                            </div>
                          ) : (
                            <>
                              {proj.workspaces.map((ws) =>
                                renderWorkspaceRow(ws, {
                                  scopeId: proj.key,
                                  showProjectMeta: false,
                                  showNodeMeta: false,
                                  indent: true,
                                }),
                              )}
                              {proj.floatingPanes.map((flt) =>
                                renderFloatingRow(flt, {
                                  scopeId: proj.key,
                                  indent: true,
                                }),
                              )}
                            </>
                          )}
                        </div>
                      )}
                    </div>
                  )
                })
              )
            ) : nodeGroups.length === 0 ? (
              <div className="text-muted-foreground px-3 py-6 text-center text-xs">没有匹配的工作区</div>
            ) : (
              nodeGroups.map((group) => {
                const cKey = `node:${group.ip}`
                const isCollapsed = !!projState.collapsed[cKey] && !filter.trim()
                const isHostPaused = pausedSet.has(group.ip)
                const isHostUnreachable = unreachableSet.has(group.ip)
                const health = nodeHealthInfo(sysinfo[group.ip])
                const healthColor = health
                  ? ['var(--ok)', 'var(--warn)', 'var(--bad)'][health.level]
                  : undefined

                return (
                  <div key={group.ip} className="flex flex-col gap-0.5">
                    <div
                      className={cn(
                        'flex h-6.5 w-full items-center gap-1 rounded-md px-2 text-[11.5px] font-medium tracking-wide transition-colors',
                        isHostPaused || isHostUnreachable
                          ? 'text-muted-foreground/60'
                          : 'text-muted-foreground/80 hover:text-foreground',
                      )}
                    >
                      <button
                        type="button"
                        onClick={() => {
                          setOpenMenuKey(null)
                          projectsStore.toggleCollapse(cKey)
                        }}
                        className="flex min-w-0 flex-1 items-center gap-1.5 text-left"
                      >
                        <ChevronRight
                          className={cn(
                            'size-3 shrink-0 opacity-70 transition-transform duration-150',
                            !isCollapsed && 'rotate-90',
                          )}
                        />
                        <Server className="size-3.5 shrink-0 opacity-70" />
                        {nodeIps.length > 1 && (
                          <span
                            className="size-1.5 shrink-0 rounded-full"
                            style={{
                              background: isHostPaused
                                ? 'var(--st-idle)'
                                : isHostUnreachable
                                  ? 'var(--bad)'
                                  : group.color,
                            }}
                            aria-hidden
                          />
                        )}
                        <span className="min-w-0 truncate">{group.label}</span>
                      </button>
                      <span className="ml-auto flex shrink-0 items-center gap-1.5">
                        {isHostPaused ? (
                          <button
                            type="button"
                            onClick={(e) => {
                              e.stopPropagation()
                              resumeHost(group.ip)
                            }}
                            title="恢复主机连接"
                            className="inline-flex items-center gap-0.5 rounded-full bg-[var(--warn-bg)] px-1.5 py-0.2 text-[10px] font-medium text-[var(--warn)] hover:opacity-85"
                          >
                            <Play className="size-2.5" />
                            <span>恢复</span>
                          </button>
                        ) : isHostUnreachable ? (
                          <span className="rounded-full bg-[var(--bad-bg)] px-1.5 py-0.2 text-[10px] text-[var(--bad)]">
                            离线
                          </span>
                        ) : health && health.level > 0 ? (
                          <span
                            title={health.title}
                            className="size-1.5 rounded-full"
                            style={{ background: healthColor }}
                            aria-label={health.title}
                          />
                        ) : null}
                        <span className="text-muted-foreground/55 font-mono text-[11px] tabular-nums">
                          {group.workspaces.length + group.floatingPanes.length}
                        </span>
                      </span>
                    </div>

                    {!isCollapsed && (
                      <div className="flex flex-col gap-0.5">
                        {group.workspaces.map((ws) =>
                          renderWorkspaceRow(ws, {
                            scopeId: cKey,
                            showProjectMeta: true,
                            showNodeMeta: false,
                          }),
                        )}
                        {group.floatingPanes.map((flt) =>
                          renderFloatingRow(flt, {
                            scopeId: cKey,
                          }),
                        )}
                      </div>
                    )}
                  </div>
                )
              })
            )}
          </div>
        )}
      </div>

      {/* Streamlined single-row Antigravity-style bottom utility bar */}
        <div
          className={cn(
            'safe-bottom text-muted-foreground flex shrink-0 items-center gap-1 pt-1.5',
            mobileHome ? 'border-border/40 border-t px-3.5 pb-1.5' : 'px-2',
          )}
        >
        <SettingsMenu placement="footer" />
        {onOpenHostManager && !mobileHome && (
          <Hint label="主机、端口与隧道管理" side="top">
            <button
              type="button"
              onClick={() => {
                if (mobile) onAfterSelect?.()
                onOpenHostManager()
              }}
              aria-label="主机与隧道管理"
              className="text-muted-foreground hover:bg-[var(--worktree-sidebar-accent)] hover:text-foreground flex size-8 shrink-0 items-center justify-center rounded-lg transition-colors"
            >
              <Server className="size-4" />
            </button>
          </Hint>
        )}
        {onOpenShortcuts && !mobileHome && (
          <Hint label="快捷键" shortcut={kbShortcuts || undefined} side="top">
            <button
              type="button"
              onClick={() => {
                if (mobile) onAfterSelect?.()
                onOpenShortcuts()
              }}
              aria-label="快捷键说明"
              className="text-muted-foreground hover:bg-[var(--worktree-sidebar-accent)] hover:text-foreground flex size-8 shrink-0 items-center justify-center rounded-lg transition-colors"
            >
              <Keyboard className="size-4" />
            </button>
          </Hint>
        )}
        <Hint label={healthHint} side="top">
          <button
            type="button"
            onClick={() => openSettings('system')}
            aria-label={healthHint}
            className="text-muted-foreground hover:bg-[var(--worktree-sidebar-accent)] hover:text-foreground ml-auto inline-flex h-7 shrink-0 items-center gap-1.5 rounded-full px-2.5 font-mono text-[11.5px] tabular-nums transition-colors"
          >
            {healthDotCls && <span className={cn('size-1.5 shrink-0 rounded-full', healthDotCls)} aria-hidden />}
            <span>{versionLabel}</span>
          </button>
        </Hint>
      </div>

      {/* Inner-edge smooth 5px drag resizer (desktop only) */}
      {!mobile && (
        <div
          role="separator"
          aria-orientation="vertical"
          aria-label="调整侧栏宽度"
          data-dragging={draggingResize ? 'true' : undefined}
          onPointerDown={(e) => {
            e.preventDefault()
            try {
              e.currentTarget.setPointerCapture(e.pointerId)
            } catch {
              /* ignore */
            }
            startXRef.current = e.clientX
            startWRef.current = pane.leftWidth
            setDraggingResize(true)
          }}
          onDoubleClick={() => paneStore.setLeftWidth(264, { persistNow: true })}
          title="拖拽调整宽度 · 双击还原"
          className={cn(
            'shell-sidebar-resizer',
            effectiveDock === 'right' ? '-left-[2px]' : '-right-[2px]',
          )}
        />
      )}

      {sharedDialogs}
    </aside>
  )
}
