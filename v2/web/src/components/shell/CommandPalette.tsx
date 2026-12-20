import { useEffect, useMemo, useRef, useState } from 'react'
import {
  AppWindow,
  ArrowLeft,
  ArrowLeftRight,
  ArrowRight,
  Columns2,
  Eraser,
  FolderOpen,
  History,
  LayoutGrid,
  Link2,
  Maximize2,
  Moon,
  Pencil,
  PictureInPicture2,
  Plus,
  PlusSquare,
  RotateCcw,
  Rows2,
  Scale,
  Search,
  Server,
  Settings,
  Sun,
  Terminal,
  Unplug,
  X,
} from 'lucide-react'
import { toast } from 'sonner'
import {
  findBlockLocation,
  getActiveSessionView,
  getActiveWindowView,
  getWindowBlockIds,
} from '@/core/objectModel'
import { appStore, useAppStore } from '@/core/store'
import { cn } from '@/core/utils'
import { ProgramIcon } from '@/components/icons/ProgramIcon'
import { StatusDot, isSignalState } from '@/components/icons/StatusDot'
import {
  effectiveSessionState,
  fuzzyScore,
  humanSessionTitle,
  sessionProvider,
  shortCwd,
} from '@/components/shell/helpers'

interface PaletteItem {
  id: string
  group: '窗口' | '会话' | '操作' | '服务器'
  title: string
  subtitle?: string
  keywords: string
  shortcut?: string
  icon: React.ReactNode
  run: () => void
}

interface RenameMode {
  target: 'session' | 'window' | 'block'
  title: string
  sessionId: string
  windowId?: string
  blockId?: string
  value: string
}

export function CommandPalette({
  open,
  onClose,
  onOpenHosts,
  onOpenPair,
  onOpenSettings,
}: {
  open: boolean
  onClose: () => void
  onOpenHosts: () => void
  onOpenPair?: () => void
  onOpenSettings: () => void
}) {
  const snap = useAppStore()
  const [query, setQuery] = useState('')
  const [selectedIdx, setSelectedIdx] = useState(0)
  const [renameMode, setRenameMode] = useState<RenameMode | null>(null)
  const inputRef = useRef<HTMLInputElement>(null)
  const listRef = useRef<HTMLDivElement>(null)

  useEffect(() => {
    if (!open) return
    setQuery('')
    setSelectedIdx(0)
    setRenameMode(null)
    const t = window.setTimeout(() => inputRef.current?.focus(), 10)
    return () => window.clearTimeout(t)
  }, [open])

  useEffect(() => {
    if (!renameMode) return
    const t = window.setTimeout(() => {
      inputRef.current?.focus()
      inputRef.current?.select()
    }, 10)
    return () => window.clearTimeout(t)
  }, [renameMode?.target])

  const activeWs = snap.workspaces.find((w) => w.id === snap.activeWorkspaceId)
  const focusedTab = activeWs ? activeWs.panes[activeWs.focusedPaneId] : undefined
  const activeNodeIp =
    (focusedTab && 'node_ip' in focusedTab && focusedTab.node_ip) ||
    activeWs?.node_ip ||
    snap.roster?.nodes.find((n) => n.self)?.node_ip ||
    snap.roster?.nodes[0]?.node_ip ||
    ''
  const activeCwd =
    (focusedTab && focusedTab.kind === 'terminal' && focusedTab.cwd) ||
    (focusedTab && focusedTab.kind === 'files' && focusedTab.path) ||
    activeWs?.cwd ||
    '~'

  const allItems = useMemo<PaletteItem[]>(() => {
    const items: PaletteItem[] = []
    const sessions = snap.roster?.sessions ?? []
    const nodes = snap.roster?.nodes ?? []
    const after = (fn: () => void) => () => {
      fn()
      onClose()
    }

    const activeV21Session = getActiveSessionView(snap.model)
    const activeV21Window = getActiveWindowView(snap.model)
    const activeV21BlockId = activeV21Window?.focused_block_id ?? null
    const activeBlockLoc = activeV21BlockId ? findBlockLocation(snap.model, activeV21BlockId) : null
    const activeWindowBlocks = getWindowBlockIds(activeV21Window)
    const swapSiblingId =
      activeV21BlockId && activeWindowBlocks.length > 1
        ? activeWindowBlocks[(activeWindowBlocks.indexOf(activeV21BlockId) + 1) % activeWindowBlocks.length]
        : null

    // v2.1 Windows (Tabs) across sessions
    for (const summary of snap.model.sessions) {
      const view = snap.model.views[summary.session_id]
      if (!view) continue
      view.windows.forEach((win, idx) => {
        const label = win.label?.trim() || `窗口 ${idx + 1}`
        items.push({
          id: `win:${summary.session_id}:${win.window_id}`,
          group: '窗口',
          title: label,
          subtitle: `${summary.label || 'default'} · ${win.layers.reduce((n, l) => n + l.blocks.length, 0)} 面板`,
          keywords: `window tab 窗口 ${label} ${summary.label} ${win.window_id}`,
          icon: <AppWindow className="size-4 text-[var(--claude)]" />,
          run: after(() => void appStore.focusWindow(summary.session_id, win.window_id)),
        })
      })
    }

    for (const s of sessions) {
      const title = humanSessionTitle(s, appStore.sessionTitle(s))
      const host = appStore.nodeLabel(s.node_ip)
      const prov = sessionProvider(s) || 'shell'
      const effSt = effectiveSessionState(s)
      items.push({
        id: `s:${s.node_ip}/${s.name}`,
        group: '会话',
        title,
        subtitle: `${host} · ${shortCwd(s.live_cwd || s.cwd)}`,
        keywords: `${title} ${s.name} ${host} ${s.node_ip} ${s.cwd} ${s.live_cwd || ''} ${prov} ${s.summary || ''}`,
        icon: (
          <span className="relative flex items-center justify-center">
            <ProgramIcon program={prov} size="xs" />
            {isSignalState(effSt) && (
              <span className="bg-popover absolute -right-0.5 -bottom-0.5 flex items-center justify-center rounded-full p-[1px]">
                <StatusDot state={effSt} className="size-1.5" />
              </span>
            )}
          </span>
        ),
        run: after(() => {
          appStore.openSession(s)
          appStore.markSeen(`${s.node_ip}/${s.name}`)
        }),
      })
    }

    for (const n of nodes) {
      const host = appStore.nodeLabel(n.node_ip)
      items.push({
        id: `new:${n.node_ip}`,
        group: '操作',
        title: `新建终端 · ${host}`,
        subtitle: n.node_ip,
        keywords: `new terminal spawn 新建终端 ${host} ${n.node_ip}`,
        icon: <Plus className="size-4 text-[var(--claude)]" />,
        run: after(() => void appStore.launchTerminal({ node_ip: n.node_ip, cwd: snap.prefs.defaultCwd || '~' })),
      })
    }
    if (nodes.length === 0) {
      items.push({
        id: 'new:default',
        group: '操作',
        title: '新建终端',
        keywords: 'new terminal spawn 新建终端',
        icon: <Terminal className="size-4 text-[var(--claude)]" />,
        run: after(() => void appStore.launchTerminal({ cwd: snap.prefs.defaultCwd || '~' })),
      })
    }

    const actions: Array<Omit<PaletteItem, 'group'>> = [
      {
        id: 'new-window',
        title: '新建窗口 (Tab)',
        subtitle: '在当前会话创建新窗口',
        keywords: 'new window tab 新建窗口',
        shortcut: '⌘T',
        icon: <AppWindow className="size-4 text-[var(--claude)]" />,
        run: after(() => void appStore.createWindow({ cwd: activeCwd })),
      },
      {
        id: 'new-session',
        title: '新建会话 (Session)',
        subtitle: '创建新的独立工作会话',
        keywords: 'new session workspace 新建会话',
        icon: <Plus className="size-4 text-[var(--claude)]" />,
        run: after(() => void appStore.createSession({ cwd: activeCwd })),
      },
      ...(activeV21Session
        ? [
            {
              id: 'new-floating',
              title: '新建浮动终端面板 (Floating Layer)',
              subtitle: '在当前窗口上方创建可拖拽浮动窗',
              keywords: 'new floating layer pane 新建 浮动',
              icon: <PlusSquare className="size-4 text-[var(--info)]" />,
              run: after(() =>
                void appStore.createFloatingLayer({
                  sessionId: activeV21Session.session_id,
                  windowId: activeV21Window?.window_id,
                  cwd: activeCwd,
                }),
              ),
            },
          ]
        : []),
      {
        id: 'split-r',
        title: '向右分屏',
        subtitle: '在当前目录新建右侧终端',
        keywords: 'split right horizontal 向右分屏',
        shortcut: '⌘D',
        icon: <Columns2 className="size-4 text-muted-foreground" />,
        run: after(() =>
          activeV21Session && activeV21BlockId
            ? void appStore.splitPane('horizontal', activeV21BlockId, { cwd: activeCwd })
            : void appStore.launchTerminal({ node_ip: activeNodeIp || undefined, cwd: activeCwd, split: 'right' }),
        ),
      },
      {
        id: 'split-d',
        title: '向下分屏',
        subtitle: '在当前目录新建下方终端',
        keywords: 'split down vertical 向下分屏',
        shortcut: '⇧⌘D',
        icon: <Rows2 className="size-4 text-muted-foreground" />,
        run: after(() =>
          activeV21Session && activeV21BlockId
            ? void appStore.splitPane('vertical', activeV21BlockId, { cwd: activeCwd })
            : void appStore.launchTerminal({ node_ip: activeNodeIp || undefined, cwd: activeCwd, split: 'down' }),
        ),
      },
      ...(activeV21Session && activeV21BlockId
        ? [
            {
              id: 'clear-term',
              title: '清空当前终端 (Clear Terminal)',
              keywords: 'clear terminal screen 清空 清屏',
              icon: <Eraser className="size-4 text-muted-foreground" />,
              run: after(() => void appStore.clearTerminal(activeV21Session.session_id, activeV21BlockId)),
            },
            {
              id: 'reset-term',
              title: '重置当前终端 (Reset Terminal)',
              keywords: 'reset terminal pty 重置 终端',
              icon: <RotateCcw className="size-4 text-muted-foreground" />,
              run: after(() => {
                void appStore.resetTerminal(activeV21Session.session_id, activeV21BlockId)
                toast.success('终端已重置')
              }),
            },
            {
              id: 'rename-pane',
              title: '重命名当前面板 (Rename Pane)',
              keywords: 'rename pane block label 重命名 面板',
              icon: <Pencil className="size-4 text-muted-foreground" />,
              run: () =>
                setRenameMode({
                  target: 'block',
                  title: '重命名当前面板',
                  sessionId: activeV21Session.session_id,
                  blockId: activeV21BlockId,
                  value: activeBlockLoc?.block.label || '',
                }),
            },
            {
              id: 'float-toggle',
              title: activeBlockLoc?.layerKind === 'floating' ? '停靠当前浮动面板' : '将当前面板设为浮动窗',
              keywords: 'float unfloat layer 浮动 停靠',
              icon: <PictureInPicture2 className="size-4 text-muted-foreground" />,
              run: after(() =>
                activeBlockLoc?.layerKind === 'floating'
                  ? void appStore.unfloatBlock(activeV21Session.session_id, activeV21BlockId)
                  : void appStore.floatBlock(activeV21Session.session_id, activeV21BlockId),
              ),
            },
            ...(swapSiblingId
              ? [
                  {
                    id: 'swap-pane',
                    title: '与相邻面板交换位置 (Swap Panes)',
                    keywords: 'swap blocks panes 交换 面板',
                    icon: <ArrowLeftRight className="size-4 text-muted-foreground" />,
                    run: after(() =>
                      void appStore.swapBlocks(activeV21Session.session_id, activeV21BlockId, swapSiblingId),
                    ),
                  },
                ]
              : []),
            {
              id: 'detach-pane',
              title: '分离当前面板 (Detach Pane)',
              keywords: 'detach block pane 分离 面板',
              icon: <Unplug className="size-4 text-muted-foreground" />,
              run: after(() => void appStore.detachBlock(activeV21Session.session_id, activeV21BlockId)),
            },
            {
              id: 'close-pane',
              title: '关闭当前面板（可撤销）',
              keywords: 'close pane block 关闭面板',
              shortcut: '⌘W',
              icon: <X className="size-4 text-muted-foreground" />,
              run: after(() => void appStore.closeBlock(activeV21Session.session_id, activeV21BlockId, true)),
            },
          ]
        : []),
      ...(activeV21Session && activeV21Window
        ? [
            {
              id: 'rename-window',
              title: '重命名当前窗口 (Rename Window)',
              keywords: 'rename window tab 重命名 窗口',
              icon: <Pencil className="size-4 text-muted-foreground" />,
              run: () =>
                setRenameMode({
                  target: 'window',
                  title: '重命名当前窗口',
                  sessionId: activeV21Session.session_id,
                  windowId: activeV21Window.window_id,
                  value: activeV21Window.label || '',
                }),
            },
          ]
        : []),
      ...(activeV21Session
        ? [
            {
              id: 'rename-session',
              title: '重命名当前会话 (Rename Session)',
              keywords: 'rename session workspace 重命名 会话',
              icon: <Pencil className="size-4 text-muted-foreground" />,
              run: () =>
                setRenameMode({
                  target: 'session',
                  title: '重命名当前会话',
                  sessionId: activeV21Session.session_id,
                  value: activeV21Session.label || '',
                }),
            },
          ]
        : []),
      {
        id: 'zoom',
        title: '切换面板最大化',
        keywords: 'zoom maximize 最大化',
        shortcut: '⇧⌘↩',
        icon: <Maximize2 className="size-4 text-muted-foreground" />,
        run: after(() => void appStore.toggleZoomBlock()),
      },
      {
        id: 'undo-close',
        title: '撤销上次关闭',
        subtitle: '恢复最近关闭的面板、窗口或会话',
        keywords: 'undo close restore 撤销关闭',
        shortcut: '⇧⌘Z',
        icon: <RotateCcw className="size-4 text-[var(--claude)]" />,
        run: after(() => void appStore.undoClose()),
      },
      {
        id: 'focus-next-pane',
        title: '切换到下一个面板',
        keywords: 'focus next pane 切换 下一个 面板',
        shortcut: '⌘]',
        icon: <ArrowRight className="size-4 text-muted-foreground" />,
        run: after(() => void appStore.focusNextPane()),
      },
      {
        id: 'focus-prev-pane',
        title: '切换到上一个面板',
        keywords: 'focus previous pane 切换 上一个 面板',
        shortcut: '⌘[',
        icon: <ArrowLeft className="size-4 text-muted-foreground" />,
        run: after(() => void appStore.focusPreviousPane()),
      },
      {
        id: 'focus-next-win',
        title: '切换到下一个窗口 (Tab)',
        keywords: 'focus next window tab 切换 下一个 窗口',
        shortcut: '⇧⌘]',
        icon: <ArrowRight className="size-4 text-muted-foreground" />,
        run: after(() => void appStore.focusNextWindow()),
      },
      {
        id: 'focus-prev-win',
        title: '切换到上一个窗口 (Tab)',
        keywords: 'focus previous window tab 切换 上一个 窗口',
        shortcut: '⇧⌘[',
        icon: <ArrowLeft className="size-4 text-muted-foreground" />,
        run: after(() => void appStore.focusPreviousWindow()),
      },
      {
        id: 'focus-prev',
        title: '返回上一个聚焦面板',
        keywords: 'focus history back previous 返回',
        shortcut: '⌥←',
        icon: <History className="size-4 text-muted-foreground" />,
        run: after(() => void appStore.focusHistoryBack()),
      },
      {
        id: 'focus-forward',
        title: '前进到下一个聚焦面板',
        keywords: 'focus history forward next 前进',
        shortcut: '⌥→',
        icon: <History className="size-4 text-muted-foreground" />,
        run: after(() => void appStore.focusHistoryForward()),
      },
      {
        id: 'balance',
        title: '均分所有分屏',
        keywords: 'balance splits reset 均分分屏',
        icon: <Scale className="size-4 text-muted-foreground" />,
        run: after(() => void appStore.balanceSplits()),
      },
      {
        id: 'overview',
        title: '打开集群总览',
        keywords: 'overview cluster 总览',
        icon: <LayoutGrid className="size-4 text-muted-foreground" />,
        run: after(() => appStore.setMainView('overview')),
      },
      {
        id: 'files',
        title: '打开文件浏览器',
        subtitle: activeNodeIp ? `${appStore.nodeLabel(activeNodeIp)} · ${shortCwd(activeCwd)}` : undefined,
        keywords: 'files fs 文件',
        icon: <FolderOpen className="size-4 text-muted-foreground" />,
        run: after(() => activeNodeIp && appStore.openFiles(activeNodeIp, activeCwd)),
      },
      ...(onOpenPair
        ? [
            {
              id: 'pair-host',
              title: '通过 kore://pair 配对新主机',
              subtitle: '粘贴配对 URI 快速接入服务器',
              keywords: 'pair uri connect host 配对 主机',
              icon: <Link2 className="size-4 text-[var(--claude)]" />,
              run: () => {
                onClose()
                onOpenPair()
              },
            },
          ]
        : []),
      {
        id: 'hosts',
        title: '管理节点与端口转发',
        subtitle: 'Peers / Tunnels / Relay / 通知',
        keywords: 'hosts peers tunnels relay 节点 端口转发',
        icon: <Server className="size-4 text-muted-foreground" />,
        run: () => {
          onClose()
          onOpenHosts()
        },
      },
      {
        id: 'settings',
        title: '打开设置',
        keywords: 'settings config 设置',
        icon: <Settings className="size-4 text-muted-foreground" />,
        run: () => {
          onClose()
          onOpenSettings()
        },
      },
      {
        id: 'theme',
        title: snap.prefs.theme === 'dark' ? '切换为浅色主题' : '切换为深色主题',
        keywords: 'theme dark light 主题 浅色 深色',
        icon:
          snap.prefs.theme === 'dark' ? (
            <Sun className="size-4 text-[var(--warn)]" />
          ) : (
            <Moon className="size-4 text-[var(--info)]" />
          ),
        run: after(() => appStore.setPrefs({ theme: snap.prefs.theme === 'dark' ? 'light' : 'dark' })),
      },
    ]
    for (const a of actions) items.push({ ...a, group: '操作' })

    for (const p of snap.profiles) {
      const isCur = p.id === snap.activeProfileId
      items.push({
        id: `p:${p.id}`,
        group: '服务器',
        title: `切换服务器 · ${p.name}`,
        subtitle: `${p.baseUrl}${isCur ? ' (当前)' : ''}`,
        keywords: `profile server switch 切换服务器 ${p.name} ${p.baseUrl}`,
        icon: <Server className="size-4 text-[var(--claude)]" />,
        run: after(() => {
          if (!isCur) void appStore.switchProfile(p.id)
        }),
      })
    }
    return items
  }, [
    snap.model,
    snap.roster?.sessions,
    snap.roster?.nodes,
    snap.profiles,
    snap.activeProfileId,
    snap.prefs.defaultCwd,
    snap.prefs.theme,
    activeNodeIp,
    activeCwd,
    onClose,
    onOpenHosts,
    onOpenPair,
    onOpenSettings,
  ])

  const filtered = useMemo(() => {
    const q = query.trim()
    if (!q) return allItems
    return allItems
      .map((item) => ({ item, score: fuzzyScore(q, `${item.title} ${item.keywords}`) }))
      .filter((x) => x.score > 0)
      .sort((a, b) => b.score - a.score)
      .map((x) => x.item)
  }, [allItems, query])

  useEffect(() => setSelectedIdx(0), [query])
  useEffect(() => {
    if (open && !renameMode) {
      listRef.current
        ?.querySelector<HTMLElement>(`[data-idx="${selectedIdx}"]`)
        ?.scrollIntoView({ block: 'nearest' })
    }
  }, [selectedIdx, open, renameMode])

  if (!open) return null

  const submitRename = async () => {
    if (!renameMode) return
    const next = renameMode.value.trim()
    if (!next) return
    try {
      if (renameMode.target === 'session') {
        await appStore.renameSession(renameMode.sessionId, next)
      } else if (renameMode.target === 'window' && renameMode.windowId) {
        await appStore.renameWindow(renameMode.sessionId, renameMode.windowId, next)
      } else if (renameMode.target === 'block' && renameMode.blockId) {
        await appStore.renameBlock(renameMode.sessionId, renameMode.blockId, next)
      }
      toast.success(`已重命名为「${next}」`)
      onClose()
    } catch {
      toast.error('重命名失败')
    }
  }

  const onKeyDown = (e: React.KeyboardEvent) => {
    if (renameMode) {
      if (e.key === 'Escape') {
        e.preventDefault()
        setRenameMode(null)
      } else if (e.key === 'Enter') {
        e.preventDefault()
        void submitRename()
      }
      return
    }
    if (e.key === 'Escape') {
      e.preventDefault()
      onClose()
    } else if (e.key === 'ArrowDown') {
      e.preventDefault()
      setSelectedIdx((i) => (filtered.length ? (i + 1) % filtered.length : 0))
    } else if (e.key === 'ArrowUp') {
      e.preventDefault()
      setSelectedIdx((i) => (filtered.length ? (i - 1 + filtered.length) % filtered.length : 0))
    } else if (e.key === 'Enter') {
      e.preventDefault()
      filtered[selectedIdx]?.run()
    }
  }

  let lastGroup: string | null = null

  return (
    <div
      onMouseDown={(e) => e.target === e.currentTarget && onClose()}
      className="fixed inset-0 z-50 flex items-start justify-center bg-black/55 px-3 pt-[12vh] backdrop-blur-xs"
    >
      <div
        onKeyDown={onKeyDown}
        className="border-border bg-popover text-popover-foreground w-full max-w-[560px] overflow-hidden rounded-[16px] border shadow-2xl"
      >
        {renameMode ? (
          <div className="p-4 space-y-3">
            <div className="flex items-center justify-between text-xs font-semibold text-foreground">
              <span className="flex items-center gap-1.5">
                <Pencil className="size-3.5 text-[var(--claude)]" />
                {renameMode.title}
              </span>
              <button
                type="button"
                onClick={() => setRenameMode(null)}
                className="text-muted-foreground hover:text-foreground text-[11px] cursor-pointer"
              >
                返回 (ESC)
              </button>
            </div>
            <div className="flex items-center gap-2">
              <input
                ref={inputRef}
                type="text"
                value={renameMode.value}
                onChange={(e) => setRenameMode({ ...renameMode, value: e.target.value })}
                placeholder="输入新名称…"
                className="border-border bg-background text-foreground focus:border-foreground/30 h-9 flex-1 rounded-lg border px-3 text-sm outline-none"
              />
              <button
                type="button"
                onClick={() => void submitRename()}
                className="bg-primary text-primary-foreground hover:opacity-90 h-9 rounded-lg px-4 text-xs font-medium cursor-pointer"
              >
                确认
              </button>
            </div>
          </div>
        ) : (
          <>
            <div className="border-border flex items-center gap-2.5 border-b px-3.5 py-2.5">
              <Search className="text-muted-foreground size-4 shrink-0" />
              <input
                ref={inputRef}
                type="text"
                value={query}
                onChange={(e) => setQuery(e.target.value)}
                placeholder="跳转会话、新建终端、执行操作…"
                className="text-foreground placeholder:text-muted-foreground/70 flex-1 bg-transparent text-[13.5px] outline-none"
              />
              <kbd className="border-border bg-muted text-muted-foreground rounded border px-1.5 py-0.5 font-mono text-[10px]">
                ESC
              </kbd>
            </div>

            <div ref={listRef} className="scrollbar-sleek max-h-[380px] overflow-y-auto p-1.5">
              {filtered.length === 0 ? (
                <div className="text-muted-foreground py-10 text-center text-xs">没有找到匹配的会话或操作</div>
              ) : (
                filtered.map((item, idx) => {
                  const showHeader = item.group !== lastGroup
                  lastGroup = item.group
                  return (
                    <div key={item.id}>
                      {showHeader && (
                        <div className="text-muted-foreground/80 px-2.5 pt-2 pb-1 text-[10.5px] font-medium tracking-wider uppercase">
                          {item.group}
                        </div>
                      )}
                      <button
                        type="button"
                        data-idx={idx}
                        onMouseEnter={() => setSelectedIdx(idx)}
                        onClick={() => item.run()}
                        className={cn(
                          'flex w-full items-center gap-2.5 rounded-[8px] px-2.5 py-2 text-left transition-colors cursor-pointer',
                          idx === selectedIdx
                            ? 'bg-[var(--onyx-selected)] text-foreground font-medium'
                            : 'text-foreground/85 hover:bg-[var(--onyx-selected)]/60 hover:text-foreground',
                        )}
                      >
                        <span className="flex size-6 shrink-0 items-center justify-center rounded-md">
                          {item.icon}
                        </span>
                        <div className="min-w-0 flex-1">
                          <div className="truncate text-[13px]">{item.title}</div>
                          {item.subtitle && (
                            <div className="text-muted-foreground truncate font-mono text-[10.5px] font-normal">
                              {item.subtitle}
                            </div>
                          )}
                        </div>
                        {item.shortcut && (
                          <kbd className="border-border bg-muted text-muted-foreground shrink-0 rounded border px-1.5 py-0.5 font-mono text-[10px] font-normal">
                            {item.shortcut}
                          </kbd>
                        )}
                      </button>
                    </div>
                  )
                })
              )}
            </div>

            <div className="border-border bg-muted/35 text-muted-foreground flex items-center justify-between border-t px-3 py-1.5 text-[10.5px]">
              <span>↑↓ 选择 · Enter 执行</span>
              <span>{filtered.length} 项结果</span>
            </div>
          </>
        )}
      </div>
    </div>
  )
}
