import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import {
  ChevronRight,
  Columns2,
  Cpu,
  ExternalLink,
  FileCode,
  FileText,
  Folder,
  FolderOpen,
  Globe,
  HardDrive,
  Image as ImageIcon,
  LayoutGrid,
  Loader2,
  MemoryStick,
  RotateCw,
  Server,
  X,
} from 'lucide-react'
import { Button } from '@/components/ui/button'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import { Hint } from '@/components/Hint'
import { useSysinfo } from '@/hooks/useSysinfo'
import { kFsList, kFsRoots, type FsEntry, type FsRoot, type NodeMetrics } from '@/lib/api'
import { buildNodes, emptyLabels, nodeName, nodeOrder } from '@/lib/kore'
import { paneStore, usePaneState } from '@/lib/pane/store'
import type { RightInspectorTab } from '@/lib/pane/types'
import { useRosterCtx } from '@/lib/roster-context'
import { normUrl } from '@/lib/wm/web'
import { cn } from '@/lib/utils'

const MIN_W = 240
const MAX_W = 440

const CODE_EXT = new Set([
  'ts', 'tsx', 'js', 'jsx', 'mjs', 'cjs', 'py', 'go', 'rs', 'c', 'h', 'cpp', 'cc', 'hpp',
  'java', 'rb', 'php', 'sh', 'bash', 'zsh', 'css', 'scss', 'less', 'html', 'xml', 'vue',
  'svelte', 'json', 'yml', 'yaml', 'toml', 'ini', 'sql', 'lua', 'kt', 'swift', 'md', 'r',
])
const IMG_EXT = new Set(['png', 'jpg', 'jpeg', 'gif', 'webp', 'svg', 'bmp', 'ico', 'avif'])

const PRESET_PORTS: Array<{ port: number; label: string }> = [
  { port: 3000, label: 'Dev' },
  { port: 5173, label: 'Vite' },
  { port: 8000, label: 'API' },
  { port: 8080, label: 'Web' },
  { port: 8198, label: 'Board' },
  { port: 8427, label: 'Service' },
]

function joinPath(base: string, name: string): string {
  return (base.endsWith('/') ? base.slice(0, -1) : base) + '/' + name
}

function fileIcon(name: string) {
  const dot = name.lastIndexOf('.')
  const ext = dot > 0 ? name.slice(dot + 1).toLowerCase() : ''
  if (IMG_EXT.has(ext)) return ImageIcon
  if (CODE_EXT.has(ext)) return FileCode
  return FileText
}

function sortEntries(entries: FsEntry[]): FsEntry[] {
  return [...entries].sort((a, b) => {
    const ad = a.kind === 'dir' ? 0 : 1
    const bd = b.kind === 'dir' ? 0 : 1
    if (ad !== bd) return ad - bd
    return a.name.localeCompare(b.name)
  })
}

function fmtGbFromKb(kb: number): string {
  const gb = kb / (1024 * 1024)
  return gb >= 100 ? `${Math.round(gb)} GB` : `${gb.toFixed(1)} GB`
}

function fmtMbOrGb(mb: number): string {
  if (mb >= 1024) return `${(mb / 1024).toFixed(1)} GB`
  return `${Math.round(mb)} MB`
}

const TABS: Array<{ id: RightInspectorTab; label: string; icon: typeof Folder }> = [
  { id: 'files', label: '文件', icon: Folder },
  { id: 'preview', label: '预览', icon: Globe },
  { id: 'node', label: '节点', icon: Server },
]

export function InspectorSidebar() {
  const pane = usePaneState()
  const { roster } = useRosterCtx()
  const sysinfo = useSysinfo()
  const [draggingResize, setDraggingResize] = useState(false)
  const [visitedTabs, setVisitedTabs] = useState<Record<RightInspectorTab, boolean>>(() => ({
    files: pane.rightTab === 'files',
    preview: pane.rightTab === 'preview',
    node: pane.rightTab === 'node',
  }))
  const startXRef = useRef(0)
  const startWRef = useRef(pane.rightWidth)

  if (!visitedTabs[pane.rightTab]) {
    setVisitedTabs((prev) => (prev[pane.rightTab] ? prev : { ...prev, [pane.rightTab]: true }))
  }

  const filesMounted = visitedTabs.files || pane.rightTab === 'files'
  const previewMounted = visitedTabs.preview || pane.rightTab === 'preview'
  const nodeMounted = visitedTabs.node || pane.rightTab === 'node'

  const prefix = roster?.prefix || 'kore-'
  const labels = roster?.labels || emptyLabels
  const nodes = useMemo(() => buildNodes(roster?.nodes || []), [roster])
  const nodeIps = useMemo(
    () => Object.keys(nodes).sort((a, b) => (nodeOrder(a, nodes) < nodeOrder(b, nodes) ? -1 : 1)),
    [nodes],
  )
  const activeTab = paneStore.activeTab()

  // Resolve active machine from focused tab, falling back to self node or first available node.
  const activeNodeIp = useMemo(() => {
    if (activeTab && (activeTab.kind === 'chat' || activeTab.kind === 'terminal' || activeTab.kind === 'files')) {
      return activeTab.node_ip
    }
    const selfIp = nodeIps.find((ip) => nodes[ip]?.self)
    return selfIp || nodeIps[0] || ''
  }, [activeTab, nodeIps, nodes])

  const activeSession = useMemo(() => {
    if (!activeTab || (activeTab.kind !== 'chat' && activeTab.kind !== 'terminal')) return undefined
    return (roster?.sessions || []).find((s) => s.node_ip === activeTab.node_ip && s.name === activeTab.name)
  }, [activeTab, roster])

  const activeNodeLabel = activeNodeIp ? nodeName(activeNodeIp, nodes, labels) : '本机'

  // Smooth left-edge drag resizer
  useEffect(() => {
    if (!draggingResize) return
    const onMove = (e: PointerEvent) => {
      const next = Math.max(MIN_W, Math.min(MAX_W, Math.round(startWRef.current + (startXRef.current - e.clientX))))
      paneStore.setRightWidth(next)
    }
    const onUp = () => setDraggingResize(false)
    window.addEventListener('pointermove', onMove)
    window.addEventListener('pointerup', onUp)
    window.addEventListener('pointercancel', onUp)
    return () => {
      window.removeEventListener('pointermove', onMove)
      window.removeEventListener('pointerup', onUp)
      window.removeEventListener('pointercancel', onUp)
    }
  }, [draggingResize])

  return (
    <aside
      aria-label="右侧检查器"
      style={{ width: Math.max(MIN_W, Math.min(MAX_W, pane.rightWidth)) }}
      className="bg-card border-border relative flex h-full shrink-0 flex-col border-l select-none"
    >
      {/* Left-edge drag resizer */}
      <div
        role="separator"
        aria-orientation="vertical"
        aria-label="调整右侧检查器宽度"
        data-dragging={draggingResize ? 'true' : undefined}
        onPointerDown={(e) => {
          e.preventDefault()
          startXRef.current = e.clientX
          startWRef.current = pane.rightWidth
          setDraggingResize(true)
        }}
        className="shell-sidebar-resizer -left-[2px]"
      />

      {/* Top 3-tab segmented strip */}
      <div className="border-border/60 flex h-[var(--chrome-header-h)] shrink-0 items-center gap-1 border-b px-2">
        <div className="bg-muted/80 flex min-w-0 flex-1 items-center gap-0.5 rounded-md p-0.5">
          {TABS.map((t) => {
            const Icon = t.icon
            const active = pane.rightTab === t.id
            return (
              <button
                key={t.id}
                type="button"
                onClick={() => paneStore.setRightTab(t.id)}
                aria-pressed={active}
                className={cn(
                  'flex h-6 flex-1 items-center justify-center gap-1 rounded-sm border px-1.5 text-[11.5px] font-medium transition-colors',
                  active
                    ? 'bg-[var(--segment-active)] border-[var(--segment-active-border)] text-foreground shadow-2xs'
                    : 'border-transparent text-muted-foreground hover:text-foreground',
                )}
              >
                <Icon className="size-3 shrink-0" />
                <span>{t.label}</span>
              </button>
            )
          })}
        </div>
        <Hint label="关闭检查器 (⌘\)">
          <button
            type="button"
            onClick={() => paneStore.setRightOpen(false)}
            aria-label="关闭右侧检查器"
            className="text-muted-foreground hover:bg-accent hover:text-foreground flex size-6 shrink-0 items-center justify-center rounded-md transition-colors"
          >
            <X className="size-3.5" />
          </button>
        </Hint>
      </div>

      {/* Tab bodies: lazy-mount on first visit and keep alive via CSS hidden to prevent reload flash */}
      <div className="min-h-0 flex-1 overflow-hidden">
        {filesMounted && (
          <div className={cn('h-full', pane.rightTab !== 'files' && 'hidden')}>
            <FilesInspectorTab
              nodeIp={activeNodeIp}
              nodeLabel={activeNodeLabel}
              activeSessionName={activeSession?.name}
              activeSessionCwd={activeSession?.live_cwd || activeSession?.cwd}
              prefix={prefix}
            />
          </div>
        )}
        {previewMounted && (
          <div className={cn('h-full', pane.rightTab !== 'preview' && 'hidden')}>
            <PreviewInspectorTab />
          </div>
        )}
        {nodeMounted && (
          <div className={cn('h-full', pane.rightTab !== 'node' && 'hidden')}>
            <NodeInspectorTab
              activeNodeIp={activeNodeIp}
              nodeIps={nodeIps}
              nodes={nodes}
              labels={labels}
              sysinfo={sysinfo}
            />
          </div>
        )}
      </div>
    </aside>
  )
}

/* ============================================================================
 * Tab 1: Files Live Explorer
 * ==========================================================================*/
function FilesInspectorTab({
  nodeIp,
  nodeLabel,
  activeSessionName,
  activeSessionCwd,
  prefix,
}: {
  nodeIp: string
  nodeLabel: string
  activeSessionName?: string
  activeSessionCwd?: string
  prefix: string
}) {
  const [rootsState, setRootsState] = useState<{
    key: string
    roots: FsRoot[]
    error: string
  }>({ key: '', roots: [], error: '' })
  const [selectedRootState, setSelectedRootState] = useState<{ nodeIp: string; path: string }>({
    nodeIp: '',
    path: '',
  })
  const [treeState, setTreeState] = useState<{
    key: string
    childrenMap: Record<string, FsEntry[]>
    expanded: Record<string, boolean>
    loadingDirs: Record<string, boolean>
    error: string
  }>({ key: '', childrenMap: {}, expanded: {}, loadingDirs: {}, error: '' })
  const [refreshTick, setRefreshTick] = useState(0)

  const bareSessionName = useMemo(() => {
    if (!activeSessionName) return ''
    return prefix && activeSessionName.startsWith(prefix)
      ? activeSessionName.slice(prefix.length)
      : activeSessionName
  }, [activeSessionName, prefix])

  const rootsKey = nodeIp ? `${nodeIp}\0${bareSessionName}\0${activeSessionCwd || ''}\0${refreshTick}` : ''
  const roots = nodeIp && rootsState.key.startsWith(`${nodeIp}\0`) ? rootsState.roots : []
  const selectedRoot = nodeIp && selectedRootState.nodeIp === nodeIp ? selectedRootState.path : ''
  const loadingRoots = Boolean(rootsKey && rootsState.key !== rootsKey)
  const rootsError = rootsState.key === rootsKey ? rootsState.error : ''

  // Fetch roots whenever nodeIp, active session context, or refreshTick changes
  useEffect(() => {
    if (!nodeIp || !rootsKey) return
    let alive = true
    kFsRoots(nodeIp)
      .then((res) => {
        if (!alive) return
        if (!res.ok) throw new Error(res.error || '无法读取目录根')
        const list = res.roots || []
        setRootsState({ key: rootsKey, roots: list, error: '' })
        // Prefer the active session's live cwd root
        const matched =
          list.find((r) => bareSessionName && String(r.label || '').split(' · ')[0] === bareSessionName) ||
          list.find((r) => activeSessionCwd && r.path === activeSessionCwd) ||
          list[0]
        setSelectedRootState((prev) => {
          const prevPath = prev.nodeIp === nodeIp ? prev.path : ''
          if (matched) return { nodeIp, path: matched.path }
          if (prevPath && list.some((r) => r.path === prevPath)) return { nodeIp, path: prevPath }
          return { nodeIp, path: list[0]?.path || '' }
        })
      })
      .catch((e) => {
        if (alive) setRootsState({ key: rootsKey, roots: [], error: (e as Error).message })
      })
    return () => {
      alive = false
    }
  }, [nodeIp, rootsKey, bareSessionName, activeSessionCwd])

  const treeKey = nodeIp && selectedRoot ? `${nodeIp}\0${selectedRoot}\0${refreshTick}` : ''
  const activeTree =
    treeState.key === treeKey
      ? treeState
      : { key: treeKey, childrenMap: {}, expanded: {}, loadingDirs: {}, error: '' }
  const { childrenMap, expanded, loadingDirs } = activeTree
  const error = rootsError || activeTree.error

  const loadSubdir = useCallback(
    async (dirPath: string) => {
      if (!nodeIp || !dirPath || !treeKey) return
      setTreeState((prev) => {
        const base =
          prev.key === treeKey
            ? prev
            : { key: treeKey, childrenMap: {}, expanded: {}, loadingDirs: {}, error: '' }
        return { ...base, loadingDirs: { ...base.loadingDirs, [dirPath]: true } }
      })
      try {
        const res = await kFsList(nodeIp, dirPath)
        if (!res.ok) throw new Error(res.error || '读取目录失败')
        const sorted = sortEntries(res.entries || [])
        setTreeState((prev) => {
          if (prev.key !== treeKey) return prev
          return {
            ...prev,
            childrenMap: { ...prev.childrenMap, [dirPath]: sorted },
            loadingDirs: { ...prev.loadingDirs, [dirPath]: false },
            error: '',
          }
        })
      } catch (e) {
        const msg = (e as Error).message
        setTreeState((prev) => {
          if (prev.key !== treeKey) return prev
          return {
            ...prev,
            loadingDirs: { ...prev.loadingDirs, [dirPath]: false },
            error: msg,
          }
        })
      }
    },
    [nodeIp, treeKey],
  )

  // Load root listing whenever nodeIp, selectedRoot, or refreshTick changes
  useEffect(() => {
    if (!nodeIp || !selectedRoot || !treeKey) return
    let alive = true
    kFsList(nodeIp, selectedRoot)
      .then((res) => {
        if (!alive) return
        if (!res.ok) throw new Error(res.error || '读取目录失败')
        setTreeState({
          key: treeKey,
          childrenMap: { [selectedRoot]: sortEntries(res.entries || []) },
          expanded: {},
          loadingDirs: { [selectedRoot]: false },
          error: '',
        })
      })
      .catch((e) => {
        if (!alive) return
        setTreeState({
          key: treeKey,
          childrenMap: {},
          expanded: {},
          loadingDirs: { [selectedRoot]: false },
          error: (e as Error).message,
        })
      })
    return () => {
      alive = false
    }
  }, [nodeIp, selectedRoot, treeKey])

  const toggleDir = (dirPath: string) => {
    const nextOpen = !expanded[dirPath]
    setTreeState((prev) => {
      const base =
        prev.key === treeKey
          ? prev
          : { key: treeKey, childrenMap: {}, expanded: {}, loadingDirs: {}, error: '' }
      return { ...base, expanded: { ...base.expanded, [dirPath]: nextOpen } }
    })
    if (nextOpen && !childrenMap[dirPath]) {
      void loadSubdir(dirPath)
    }
  }

  const openInFilesTab = (dirPath: string, selectedFile?: string, split?: 'right') => {
    if (!nodeIp || !selectedRoot) return
    paneStore.setMainMode('workbench')
    paneStore.openFiles(
      {
        node_ip: nodeIp,
        root: selectedRoot,
        path: dirPath,
        nodeName: nodeLabel,
        selectedFile,
      },
      split ? { split } : undefined,
    )
  }

  const rootEntries = selectedRoot ? childrenMap[selectedRoot] : undefined
  const isRootLoading =
    loadingRoots ||
    (Boolean(selectedRoot) &&
      ((rootEntries === undefined && !activeTree.error) || !!loadingDirs[selectedRoot]))

  const renderTree = (dirPath: string, depth: number): ReactNode => {
    const items = childrenMap[dirPath]
    if (!items) return null
    if (items.length === 0) {
      return (
        <div
          style={{ paddingLeft: 12 + depth * 14 }}
          className="text-muted-foreground/65 py-1 text-[11px] italic"
        >
          空目录
        </div>
      )
    }
    return items.map((entry) => {
      const fullPath = joinPath(dirPath, entry.name)
      const isDir = entry.kind === 'dir'
      const isOpen = !!expanded[fullPath]
      const isLoading = !!loadingDirs[fullPath]
      const Icon = isDir ? (isOpen ? FolderOpen : Folder) : fileIcon(entry.name)

      return (
        <div key={fullPath}>
          <div
            role="button"
            tabIndex={0}
            style={{ paddingLeft: 8 + depth * 14 }}
            onClick={() => {
              if (isDir) toggleDir(fullPath)
              else openInFilesTab(dirPath, fullPath)
            }}
            onKeyDown={(e) => {
              if (e.target === e.currentTarget && (e.key === 'Enter' || e.key === ' ')) {
                e.preventDefault()
                if (isDir) toggleDir(fullPath)
                else openInFilesTab(dirPath, fullPath)
              }
            }}
            title={fullPath}
            className="group/fs hover:bg-accent/70 flex h-7 cursor-pointer items-center gap-1.5 rounded-md pr-1.5 text-[12px] transition-colors"
          >
            {isDir ? (
              isLoading ? (
                <Loader2 className="text-muted-foreground size-3 shrink-0 animate-spin" />
              ) : (
                <ChevronRight
                  className={cn(
                    'text-muted-foreground/80 size-3 shrink-0 transition-transform duration-150',
                    isOpen && 'rotate-90',
                  )}
                />
              )
            ) : (
              <span className="w-3 shrink-0" aria-hidden />
            )}
            <Icon
              className={cn(
                'size-3.5 shrink-0',
                isDir ? 'text-[var(--info)]' : 'text-muted-foreground',
              )}
            />
            <span className="text-foreground/90 min-w-0 flex-1 truncate font-mono text-[11.5px]">
              {entry.name}
            </span>
            <button
              type="button"
              title="右侧分屏打开"
              aria-label="右侧分屏打开"
              onClick={(e) => {
                e.stopPropagation()
                if (isDir) openInFilesTab(fullPath, undefined, 'right')
                else openInFilesTab(dirPath, fullPath, 'right')
              }}
              className="text-muted-foreground hover:bg-background hover:text-foreground pointer-events-none flex size-5 shrink-0 items-center justify-center rounded opacity-0 transition-opacity group-hover/fs:pointer-events-auto group-hover/fs:opacity-100 group-focus-within/fs:pointer-events-auto group-focus-within/fs:opacity-100 touch:pointer-events-auto touch:opacity-100"
            >
              <Columns2 className="size-3" />
            </button>
          </div>
          {isDir && isOpen && renderTree(fullPath, depth + 1)}
        </div>
      )
    })
  }

  return (
    <div className="flex h-full flex-col">
      {/* Root selector & controls */}
      <div className="border-border/60 flex shrink-0 flex-col gap-1.5 border-b p-2">
        <div className="flex items-center gap-1">
          <div className="min-w-0 flex-1">
            <Select
              value={selectedRoot}
              onValueChange={(path) => setSelectedRootState({ nodeIp, path })}
              disabled={!roots.length}
            >
              <SelectTrigger className="h-7 w-full text-xs">
                <SelectValue placeholder={loadingRoots ? '加载目录…' : '选择根目录'} />
              </SelectTrigger>
              <SelectContent>
                {roots.map((r) => (
                  <SelectItem key={r.path} value={r.path} className="text-xs">
                    <span className="truncate">{r.label}</span>
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </div>
          <Hint label="刷新文件树">
            <button
              type="button"
              onClick={() => setRefreshTick((t) => t + 1)}
              aria-label="刷新文件树"
              className="text-muted-foreground hover:bg-accent hover:text-foreground flex size-7 shrink-0 items-center justify-center rounded-md transition-colors"
            >
              <RotateCw className={cn('size-3.5', isRootLoading && 'animate-spin')} />
            </button>
          </Hint>
        </div>

        {/* Breadcrumb path + open full file manager button */}
        <div className="flex items-center gap-1.5">
          <span
            title={selectedRoot}
            className="text-muted-foreground min-w-0 flex-1 truncate font-mono text-[10.5px]"
          >
            {nodeLabel} · {selectedRoot || '—'}
          </span>
        </div>
        <Button
          variant="outline"
          size="sm"
          disabled={!selectedRoot}
          onClick={() => openInFilesTab(selectedRoot)}
          className="h-7 w-full justify-center gap-1.5 text-[11.5px]"
        >
          <FolderOpen className="size-3.5" />
          在主面板打开文件管理器
        </Button>
      </div>

      {/* Expandable file list */}
      <div className="scrollbar-sleek min-h-0 flex-1 overflow-y-auto p-1.5">
        {!nodeIp ? (
          <div className="text-muted-foreground px-2 py-6 text-center text-xs">暂无在线节点</div>
        ) : error ? (
          <div className="text-bad bg-bad-bg m-1 rounded-md px-2.5 py-2 text-xs">{error}</div>
        ) : isRootLoading && !rootEntries ? (
          <div className="text-muted-foreground flex items-center justify-center gap-1.5 py-8 text-xs">
            <Loader2 className="size-3.5 animate-spin" />
            读取目录中…
          </div>
        ) : rootEntries ? (
          renderTree(selectedRoot, 0)
        ) : (
          <div className="text-muted-foreground px-2 py-6 text-center text-xs">暂无可浏览目录</div>
        )}
      </div>
    </div>
  )
}

/* ============================================================================
 * Tab 2: Quick Browser Launcher
 * ==========================================================================*/
function PreviewInspectorTab() {
  const [input, setInput] = useState('')

  const launch = (raw: string, split?: 'right') => {
    const url = normUrl(raw)
    paneStore.setMainMode('workbench')
    paneStore.openBrowser(url, split ? { split } : undefined)
  }

  return (
    <div className="scrollbar-sleek flex h-full flex-col gap-4 overflow-y-auto p-3">
      <div className="flex flex-col gap-2">
        <div className="text-foreground text-xs font-medium">快速预览 / 内部服务</div>
        <p className="text-muted-foreground text-[11px] leading-relaxed">
          输入端口号（如 <code className="bg-muted rounded px-1 font-mono">5173</code>）或服务地址，通过看板安全反向代理在工作台内打开。
        </p>
        <input
          value={input}
          onChange={(e) => setInput(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === 'Enter') {
              e.preventDefault()
              launch(input, e.shiftKey || e.metaKey || e.ctrlKey ? 'right' : undefined)
            }
          }}
          placeholder="5173、localhost:8080 或 http://..."
          spellCheck={false}
          autoComplete="off"
          aria-label="预览地址或端口"
          className="bg-background border-border focus:border-ring focus:ring-ring/30 h-8 w-full rounded-md border px-2.5 font-mono text-xs outline-none focus:ring-2"
        />
        <div className="grid grid-cols-2 gap-1.5">
          <Button size="sm" className="h-7.5 text-xs" onClick={() => launch(input)}>
            <Globe className="size-3.5" />
            在当前面板打开
          </Button>
          <Button size="sm" variant="outline" className="h-7.5 text-xs" onClick={() => launch(input, 'right')}>
            <Columns2 className="size-3.5" />
            右侧分屏打开
          </Button>
        </div>
      </div>

      <div className="border-border/60 flex flex-col gap-2 border-t pt-3">
        <div className="text-muted-foreground text-[11px] font-medium">常用本地端口</div>
        <div className="grid grid-cols-2 gap-1.5">
          {PRESET_PORTS.map((p) => (
            <div
              key={p.port}
              role="button"
              tabIndex={0}
              onClick={() => launch(String(p.port))}
              onKeyDown={(e) => {
                if (e.target === e.currentTarget && (e.key === 'Enter' || e.key === ' ')) {
                  e.preventDefault()
                  launch(String(p.port))
                }
              }}
              className="group/port bg-background/60 border-border/70 hover:border-foreground/25 hover:bg-accent/50 flex cursor-pointer items-center justify-between rounded-lg border px-2.5 py-2 transition-colors"
            >
              <div className="flex flex-col">
                <span className="text-foreground font-mono text-xs font-semibold tabular-nums">:{p.port}</span>
                <span className="text-muted-foreground text-[10px]">{p.label}</span>
              </div>
              <div className="relative flex size-6 shrink-0 items-center justify-center">
                <ExternalLink className="text-muted-foreground/60 pointer-events-none size-3 transition-opacity group-hover/port:opacity-0 group-focus-within/port:opacity-0 touch:opacity-0" />
                <button
                  type="button"
                  title={`右侧分屏打开 :${p.port}`}
                  aria-label={`右侧分屏打开 ${p.port}`}
                  onClick={(e) => {
                    e.stopPropagation()
                    launch(String(p.port), 'right')
                  }}
                  className="text-muted-foreground hover:bg-background hover:text-foreground pointer-events-none absolute inset-0 flex items-center justify-center rounded opacity-0 transition-opacity group-hover/port:pointer-events-auto group-hover/port:opacity-100 group-focus-within/port:pointer-events-auto group-focus-within/port:opacity-100 touch:pointer-events-auto touch:opacity-100"
                >
                  <Columns2 className="size-3" />
                </button>
              </div>
            </div>
          ))}
        </div>
      </div>
    </div>
  )
}

/* ============================================================================
 * Tab 3: Live Node Telemetry
 * ==========================================================================*/
function MetricBar({
  icon: Icon,
  label,
  valueText,
  subText,
  pct,
  level,
}: {
  icon: typeof Cpu
  label: string
  valueText: string
  subText?: string
  pct: number
  level: 0 | 1 | 2
}) {
  const clamped = Math.max(0, Math.min(100, pct))
  const barColor = ['var(--ok)', 'var(--warn)', 'var(--bad)'][level]
  const textCls = level === 2 ? 'text-bad' : level === 1 ? 'text-warn' : 'text-foreground'
  return (
    <div className="flex flex-col gap-1">
      <div className="flex items-center justify-between gap-2 text-xs">
        <span className="text-muted-foreground flex items-center gap-1.5">
          <Icon className="size-3.5 shrink-0" />
          <span>{label}</span>
        </span>
        <span className="tabular-nums">
          <span className={cn('font-medium', textCls)}>{valueText}</span>
          {subText && <span className="text-muted-foreground ml-1 text-[11px]">{subText}</span>}
        </span>
      </div>
      <div className="bg-muted h-1.5 w-full overflow-hidden rounded-full">
        <div
          className="h-full rounded-full transition-[width,background-color] duration-300"
          style={{ width: `${clamped}%`, background: barColor }}
        />
      </div>
    </div>
  )
}

function NodeInspectorTab({
  activeNodeIp,
  nodeIps,
  nodes,
  labels,
  sysinfo,
}: {
  activeNodeIp: string
  nodeIps: string[]
  nodes: ReturnType<typeof buildNodes>
  labels: typeof emptyLabels
  sysinfo: Record<string, NodeMetrics>
}) {
  const [pickedIp, setPickedIp] = useState('')
  const targetIp = pickedIp && nodes[pickedIp] ? pickedIp : activeNodeIp
  const node = targetIp ? nodes[targetIp] : undefined
  const sys = targetIp ? sysinfo[targetIp] : undefined

  const cpuRatio = sys?.load1 != null && sys.cpus ? sys.load1 / sys.cpus : 0
  const cpuPct = Math.round(Math.min(100, cpuRatio * 100))
  const cpuLevel: 0 | 1 | 2 = cpuRatio >= 1.5 ? 2 : cpuRatio >= 1 ? 1 : 0

  const memUsedKb = sys?.mem_total_kb ? sys.mem_total_kb - (sys.mem_avail_kb ?? 0) : 0
  const memPct = sys?.mem_total_kb ? Math.round((100 * memUsedKb) / sys.mem_total_kb) : 0
  const memLevel: 0 | 1 | 2 = memPct >= 90 ? 2 : memPct >= 75 ? 1 : 0

  const diskUsedKb = sys?.disk_used_kb ?? 0
  const diskPct = sys?.disk_total_kb ? Math.round((100 * diskUsedKb) / sys.disk_total_kb) : 0
  const diskLevel: 0 | 1 | 2 = diskPct >= 90 ? 2 : diskPct >= 75 ? 1 : 0

  return (
    <div className="scrollbar-sleek flex h-full flex-col gap-3.5 overflow-y-auto p-3">
      {/* Node selector if multiple machines exist */}
      {nodeIps.length > 1 && (
        <Select value={targetIp} onValueChange={setPickedIp}>
          <SelectTrigger className="h-7.5 w-full text-xs">
            <SelectValue placeholder="选择节点" />
          </SelectTrigger>
          <SelectContent>
            {nodeIps.map((ip) => (
              <SelectItem key={ip} value={ip} className="text-xs">
                {nodeName(ip, nodes, labels)} · {ip}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
      )}

      {/* Node identity card */}
      {node ? (
        <div className="bg-background/60 border-border/70 flex flex-col gap-1.5 rounded-lg border p-2.5">
          <div className="flex items-center gap-2">
            <span
              className="size-2 shrink-0 rounded-full"
              style={{ background: node.color }}
              aria-hidden
            />
            <span className="text-foreground min-w-0 flex-1 truncate text-xs font-semibold">
              {nodeName(node.ip, nodes, labels)}
            </span>
            <span className="bg-muted text-muted-foreground rounded px-1.5 py-0.5 text-[10px] font-medium">
              {node.self ? 'server' : 'client'}
            </span>
          </div>
          <div className="text-muted-foreground flex flex-wrap items-center gap-x-2 gap-y-0.5 font-mono text-[11px]">
            <span>{node.ip}</span>
            {node.hostname && <span className="truncate">· {node.hostname.split('.')[0]}</span>}
          </div>
          {sys?.kore_version && (
            <div className="text-muted-foreground text-[10.5px] tabular-nums">
              kore {sys.kore_version.startsWith('v') ? sys.kore_version : 'v' + sys.kore_version}
            </div>
          )}
        </div>
      ) : (
        <div className="text-muted-foreground py-4 text-center text-xs">暂无在线节点</div>
      )}

      {/* Live metrics */}
      {sys ? (
        <div className="flex flex-col gap-3">
          {sys.load1 != null && (
            <MetricBar
              icon={Cpu}
              label="负载 / CPU"
              valueText={sys.load1.toFixed(2)}
              subText={sys.cpus ? `/ ${sys.cpus} cores` : undefined}
              pct={cpuPct}
              level={cpuLevel}
            />
          )}
          {sys.mem_total_kb ? (
            <MetricBar
              icon={MemoryStick}
              label="内存"
              valueText={`${memPct}%`}
              subText={`${fmtGbFromKb(memUsedKb)} / ${fmtGbFromKb(sys.mem_total_kb)}`}
              pct={memPct}
              level={memLevel}
            />
          ) : null}
          {sys.disk_total_kb ? (
            <MetricBar
              icon={HardDrive}
              label="磁盘"
              valueText={`${diskPct}%`}
              subText={`${fmtGbFromKb(diskUsedKb)} / ${fmtGbFromKb(sys.disk_total_kb)}`}
              pct={diskPct}
              level={diskLevel}
            />
          ) : null}

          {sys.gpus && sys.gpus.length > 0 && (
            <div className="border-border/60 flex flex-col gap-2.5 border-t pt-2.5">
              <div className="text-muted-foreground text-[11px] font-medium">
                GPU 利用率（{sys.gpus.length} 卡）
              </div>
              {sys.gpus.map((g, idx) => {
                const gPct = Math.round(g.util)
                const gLevel: 0 | 1 | 2 = gPct >= 90 ? 2 : gPct >= 75 ? 1 : 0
                return (
                  <MetricBar
                    key={idx}
                    icon={Cpu}
                    label={`GPU ${idx}`}
                    valueText={`${gPct}%`}
                    subText={
                      g.mem_total
                        ? `${fmtMbOrGb(g.mem_used)} / ${fmtMbOrGb(g.mem_total)}`
                        : undefined
                    }
                    pct={gPct}
                    level={gLevel}
                  />
                )
              })}
            </div>
          )}
        </div>
      ) : (
        node && (
          <div className="text-muted-foreground py-4 text-center text-xs">
            等待节点遥测数据…
          </div>
        )
      )}

      <div className="mt-auto pt-2">
        <Button
          variant="outline"
          size="sm"
          className="h-8 w-full justify-center gap-1.5 text-xs"
          onClick={() => paneStore.setMainMode('overview')}
        >
          <LayoutGrid className="size-3.5" />
          前往集群总览
        </Button>
      </div>
    </div>
  )
}
