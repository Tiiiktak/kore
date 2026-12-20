import { useEffect, useMemo, useRef, useState } from 'react'
import {
  AppWindow,
  ArrowLeft,
  ArrowLeftRight,
  ArrowRight,
  Columns2,
  Eraser,
  FolderOpen,
  Globe,
  History,
  Languages,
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
import { useI18n } from '@/core/useI18n'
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
  group: string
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
  const { t, lang, setLanguage } = useI18n()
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
    const timer = window.setTimeout(() => inputRef.current?.focus(), 10)
    return () => window.clearTimeout(timer)
  }, [open])

  useEffect(() => {
    if (!renameMode) return
    const timer = window.setTimeout(() => {
      inputRef.current?.focus()
      inputRef.current?.select()
    }, 10)
    return () => window.clearTimeout(timer)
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

    const groupTab = t('palette.groupTab')
    const groupSession = t('palette.groupSession')
    const groupAction = t('palette.groupAction')
    const groupServer = t('palette.groupServer')

    // v2.1 Tabs (Windows) across Sessions
    for (const summary of snap.model.sessions) {
      const view = snap.model.views[summary.session_id]
      if (!view) continue
      view.windows.forEach((win, idx) => {
        const label = win.label?.trim() || t('sidebar.tabFallback', { index: idx + 1 })
        const count = win.layers.reduce((n, l) => n + l.blocks.length, 0)
        items.push({
          id: `win:${summary.session_id}:${win.window_id}`,
          group: groupTab,
          title: label,
          subtitle: `${summary.label || 'default'} · ${t('sidebar.panelCount', { count })}`,
          keywords: `window tab 标签页 窗口 ${label} ${summary.label} ${win.window_id}`,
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
        group: groupSession,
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
        group: groupAction,
        title: t('palette.newTerminalOn', { host }),
        subtitle: n.node_ip,
        keywords: `new terminal spawn 新建终端 ${host} ${n.node_ip}`,
        icon: <Plus className="size-4 text-[var(--claude)]" />,
        run: after(() => void appStore.launchTerminal({ node_ip: n.node_ip, cwd: snap.prefs.defaultCwd || '~' })),
      })
    }

    const actions: Array<Omit<PaletteItem, 'group'>> = [
      {
        id: 'new-tab-terminal',
        title: t('palette.newTabTerminal'),
        subtitle: t('palette.newTabTerminalSub'),
        keywords: 'new window tab terminal 新建标签页 终端',
        shortcut: '⌘T',
        icon: <Terminal className="size-4 text-[var(--claude)]" />,
        run: after(() => void appStore.createWindow({ cwd: activeCwd })),
      },
      {
        id: 'new-tab-file',
        title: t('palette.newTabFile'),
        subtitle: t('palette.newTabFileSub'),
        keywords: 'new window tab file files explorer 新建标签页 文件',
        icon: <FolderOpen className="size-4 text-[var(--claude)]" />,
        run: after(() => appStore.openFiles(activeNodeIp, activeCwd)),
      },
      {
        id: 'new-tab-browser',
        title: t('palette.newTabBrowser'),
        subtitle: t('palette.newTabBrowserSub'),
        keywords: 'new window tab browser preview web 新建标签页 浏览器',
        icon: <Globe className="size-4 text-[var(--info)]" />,
        run: after(() => appStore.openBrowser('', { node_ip: activeNodeIp || undefined })),
      },
      {
        id: 'new-session',
        title: t('palette.newSession'),
        subtitle: t('palette.newSessionSub'),
        keywords: 'new session project workspace 新建项目 会话',
        icon: <Plus className="size-4 text-[var(--claude)]" />,
        run: after(() => void appStore.createSession({ cwd: activeCwd })),
      },
      {
        id: 'split-r-terminal',
        title: t('palette.splitRightTerminal'),
        keywords: 'split right horizontal terminal 向右分屏 终端',
        shortcut: '⌘D',
        icon: <Columns2 className="size-4 text-muted-foreground" />,
        run: after(() =>
          activeV21Session && activeV21BlockId
            ? void appStore.splitPane('horizontal', activeV21BlockId, { cwd: activeCwd })
            : void appStore.launchTerminal({ node_ip: activeNodeIp || undefined, cwd: activeCwd, split: 'right' }),
        ),
      },
      {
        id: 'split-r-file',
        title: t('palette.splitRightFile'),
        keywords: 'split right horizontal file files 向右分屏 文件',
        icon: <FolderOpen className="size-4 text-[var(--claude)]" />,
        run: after(() =>
          appStore.openFiles(activeNodeIp, activeCwd, {
            split: 'right',
            sessionId: activeV21Session?.session_id,
            anchorBlockId: activeV21BlockId ?? undefined,
          }),
        ),
      },
      {
        id: 'split-r-browser',
        title: t('palette.splitRightBrowser'),
        keywords: 'split right horizontal browser web preview 向右分屏 浏览器',
        icon: <Globe className="size-4 text-[var(--info)]" />,
        run: after(() =>
          appStore.openBrowser('', {
            node_ip: activeNodeIp || undefined,
            split: 'right',
            sessionId: activeV21Session?.session_id,
            anchorBlockId: activeV21BlockId ?? undefined,
          }),
        ),
      },
      {
        id: 'split-d-terminal',
        title: t('palette.splitDownTerminal'),
        keywords: 'split down vertical terminal 向下分屏 终端',
        shortcut: '⇧⌘D',
        icon: <Rows2 className="size-4 text-muted-foreground" />,
        run: after(() =>
          activeV21Session && activeV21BlockId
            ? void appStore.splitPane('vertical', activeV21BlockId, { cwd: activeCwd })
            : void appStore.launchTerminal({ node_ip: activeNodeIp || undefined, cwd: activeCwd, split: 'down' }),
        ),
      },
      {
        id: 'split-d-file',
        title: t('palette.splitDownFile'),
        keywords: 'split down vertical file files 向下分屏 文件',
        icon: <FolderOpen className="size-4 text-[var(--claude)]" />,
        run: after(() =>
          appStore.openFiles(activeNodeIp, activeCwd, {
            split: 'down',
            sessionId: activeV21Session?.session_id,
            anchorBlockId: activeV21BlockId ?? undefined,
          }),
        ),
      },
      {
        id: 'split-d-browser',
        title: t('palette.splitDownBrowser'),
        keywords: 'split down vertical browser web preview 向下分屏 浏览器',
        icon: <Globe className="size-4 text-[var(--info)]" />,
        run: after(() =>
          appStore.openBrowser('', {
            node_ip: activeNodeIp || undefined,
            split: 'down',
            sessionId: activeV21Session?.session_id,
            anchorBlockId: activeV21BlockId ?? undefined,
          }),
        ),
      },
      ...(activeV21Session
        ? [
            {
              id: 'new-floating-terminal',
              title: t('palette.newFloatingTerminal'),
              subtitle: t('palette.newFloatingSub'),
              keywords: 'new floating layer pane terminal 新建 浮动 终端',
              icon: <PlusSquare className="size-4 text-[var(--info)]" />,
              run: after(() =>
                void appStore.createFloatingLayer({
                  sessionId: activeV21Session.session_id,
                  windowId: activeV21Window?.window_id,
                  cwd: activeCwd,
                }),
              ),
            },
            {
              id: 'new-floating-file',
              title: t('palette.newFloatingFile'),
              subtitle: t('palette.newFloatingSub'),
              keywords: 'new floating layer pane file files 新建 浮动 文件',
              icon: <FolderOpen className="size-4 text-[var(--claude)]" />,
              run: after(() =>
                appStore.openFiles(activeNodeIp, activeCwd, {
                  floating: true,
                  sessionId: activeV21Session.session_id,
                }),
              ),
            },
            {
              id: 'new-floating-browser',
              title: t('palette.newFloatingBrowser'),
              subtitle: t('palette.newFloatingSub'),
              keywords: 'new floating layer pane browser web 新建 浮动 浏览器',
              icon: <Globe className="size-4 text-[var(--info)]" />,
              run: after(() =>
                appStore.openBrowser('', {
                  node_ip: activeNodeIp || undefined,
                  floating: true,
                  sessionId: activeV21Session.session_id,
                }),
              ),
            },
          ]
        : []),
      ...(activeV21Session && activeV21BlockId
        ? [
            {
              id: 'clear-term',
              title: t('pane.clearTerminal'),
              keywords: 'clear terminal screen 清空 清屏',
              icon: <Eraser className="size-4 text-muted-foreground" />,
              run: after(() => void appStore.clearTerminal(activeV21Session.session_id, activeV21BlockId)),
            },
            {
              id: 'reset-term',
              title: t('pane.resetTerminal'),
              keywords: 'reset terminal pty 重置 终端',
              icon: <RotateCcw className="size-4 text-muted-foreground" />,
              run: after(() => {
                void appStore.resetTerminal(activeV21Session.session_id, activeV21BlockId)
                toast.success(t('pane.terminalResetToast'))
              }),
            },
            {
              id: 'rename-pane',
              title: t('palette.renamePane'),
              keywords: 'rename pane block label 重命名 面板',
              icon: <Pencil className="size-4 text-muted-foreground" />,
              run: () =>
                setRenameMode({
                  target: 'block',
                  title: t('palette.renamePane'),
                  sessionId: activeV21Session.session_id,
                  blockId: activeV21BlockId,
                  value: activeBlockLoc?.block.label || '',
                }),
            },
            {
              id: 'float-toggle',
              title: activeBlockLoc?.layerKind === 'floating' ? t('pane.unfloatPanel') : t('pane.floatPanel'),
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
                    title: t('palette.swapPane'),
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
              title: t('pane.detachPanel'),
              keywords: 'detach block pane 分离 面板',
              icon: <Unplug className="size-4 text-muted-foreground" />,
              run: after(() => void appStore.detachBlock(activeV21Session.session_id, activeV21BlockId)),
            },
            {
              id: 'close-pane',
              title: t('pane.closePanelAria'),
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
              title: t('palette.renameTab'),
              keywords: 'rename window tab 重命名 标签页 窗口',
              icon: <Pencil className="size-4 text-muted-foreground" />,
              run: () =>
                setRenameMode({
                  target: 'window',
                  title: t('palette.renameTab'),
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
              title: t('palette.renameSession'),
              keywords: 'rename session project workspace 重命名 项目 会话',
              icon: <Pencil className="size-4 text-muted-foreground" />,
              run: () =>
                setRenameMode({
                  target: 'session',
                  title: t('palette.renameSession'),
                  sessionId: activeV21Session.session_id,
                  value: activeV21Session.label || '',
                }),
            },
          ]
        : []),
      {
        id: 'zoom',
        title: t('pane.zoomPanel'),
        keywords: 'zoom maximize 最大化',
        shortcut: '⇧⌘↩',
        icon: <Maximize2 className="size-4 text-muted-foreground" />,
        run: after(() => void appStore.toggleZoomBlock()),
      },
      {
        id: 'undo-close',
        title: t('palette.undoClose'),
        subtitle: t('palette.undoCloseSub'),
        keywords: 'undo close restore 撤销关闭',
        shortcut: '⇧⌘Z',
        icon: <RotateCcw className="size-4 text-[var(--claude)]" />,
        run: after(() => void appStore.undoClose()),
      },
      {
        id: 'focus-next-pane',
        title: t('palette.focusNextPane'),
        keywords: 'focus next pane 切换 下一个 面板',
        shortcut: '⌘]',
        icon: <ArrowRight className="size-4 text-muted-foreground" />,
        run: after(() => void appStore.focusNextPane()),
      },
      {
        id: 'focus-prev-pane',
        title: t('palette.focusPrevPane'),
        keywords: 'focus previous pane 切换 上一个 面板',
        shortcut: '⌘[',
        icon: <ArrowLeft className="size-4 text-muted-foreground" />,
        run: after(() => void appStore.focusPreviousPane()),
      },
      {
        id: 'focus-next-win',
        title: t('palette.focusNextTab'),
        keywords: 'focus next window tab 切换 下一个 标签页 窗口',
        shortcut: '⇧⌘]',
        icon: <ArrowRight className="size-4 text-muted-foreground" />,
        run: after(() => void appStore.focusNextWindow()),
      },
      {
        id: 'focus-prev-win',
        title: t('palette.focusPrevTab'),
        keywords: 'focus previous window tab 切换 上一个 标签页 窗口',
        shortcut: '⇧⌘[',
        icon: <ArrowLeft className="size-4 text-muted-foreground" />,
        run: after(() => void appStore.focusPreviousWindow()),
      },
      {
        id: 'focus-prev',
        title: t('palette.focusBack'),
        keywords: 'focus history back previous 返回',
        shortcut: '⌥←',
        icon: <History className="size-4 text-muted-foreground" />,
        run: after(() => void appStore.focusHistoryBack()),
      },
      {
        id: 'focus-forward',
        title: t('palette.focusForward'),
        keywords: 'focus history forward next 前进',
        shortcut: '⌥→',
        icon: <History className="size-4 text-muted-foreground" />,
        run: after(() => void appStore.focusHistoryForward()),
      },
      {
        id: 'balance',
        title: t('pane.balanceSplits'),
        keywords: 'balance splits reset 均分分屏',
        icon: <Scale className="size-4 text-muted-foreground" />,
        run: after(() => void appStore.balanceSplits()),
      },
      {
        id: 'overview',
        title: t('palette.openOverview'),
        keywords: 'overview cluster 总览',
        icon: <LayoutGrid className="size-4 text-muted-foreground" />,
        run: after(() => appStore.setMainView('overview')),
      },
      ...(onOpenPair
        ? [
            {
              id: 'pair-host',
              title: t('palette.pairHost'),
              subtitle: t('palette.pairHostSub'),
              keywords: 'pair uri connect host node 配对 节点 主机',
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
        title: t('palette.manageHosts'),
        subtitle: t('palette.manageHostsSub'),
        keywords: 'hosts peers tunnels relay 节点 端口转发',
        icon: <Server className="size-4 text-muted-foreground" />,
        run: () => {
          onClose()
          onOpenHosts()
        },
      },
      {
        id: 'settings',
        title: t('palette.openSettings'),
        keywords: 'settings config 设置',
        icon: <Settings className="size-4 text-muted-foreground" />,
        run: () => {
          onClose()
          onOpenSettings()
        },
      },
      {
        id: 'theme',
        title: snap.prefs.theme === 'dark' ? t('palette.switchToLight') : t('palette.switchToDark'),
        keywords: 'theme dark light 主题 浅色 深色',
        icon:
          snap.prefs.theme === 'dark' ? (
            <Sun className="size-4 text-[var(--warn)]" />
          ) : (
            <Moon className="size-4 text-[var(--info)]" />
          ),
        run: after(() => appStore.setPrefs({ theme: snap.prefs.theme === 'dark' ? 'light' : 'dark' })),
      },
      {
        id: 'language',
        title: t('palette.switchLanguage'),
        keywords: 'language locale english chinese i18n 语言 中文 英文',
        icon: <Languages className="size-4 text-[var(--claude)]" />,
        run: after(() => setLanguage(lang === 'zh-Hans' ? 'en' : 'zh-Hans')),
      },
    ]
    for (const a of actions) items.push({ ...a, group: groupAction })

    for (const p of snap.profiles) {
      const isCur = p.id === snap.activeProfileId
      items.push({
        id: `p:${p.id}`,
        group: groupServer,
        title: t('palette.switchServer', { name: p.name }),
        subtitle: `${p.baseUrl}${isCur ? t('palette.currentBadge') : ''}`,
        keywords: `profile server node switch 切换服务器 节点 ${p.name} ${p.baseUrl}`,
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
    lang,
    setLanguage,
    t,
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
      toast.success(t('palette.renamedToast', { name: next }))
      onClose()
    } catch {
      toast.error(t('sidebar.renameFailed'))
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
                {t('palette.backEsc')}
              </button>
            </div>
            <div className="flex items-center gap-2">
              <input
                ref={inputRef}
                type="text"
                value={renameMode.value}
                onChange={(e) => setRenameMode({ ...renameMode, value: e.target.value })}
                placeholder={t('palette.newNamePlaceholder')}
                className="border-border bg-background text-foreground focus:border-foreground/30 h-9 flex-1 rounded-lg border px-3 text-sm outline-none"
              />
              <button
                type="button"
                onClick={() => void submitRename()}
                className="bg-primary text-primary-foreground hover:opacity-90 h-9 rounded-lg px-4 text-xs font-medium cursor-pointer"
              >
                {t('app.confirm')}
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
                placeholder={t('palette.placeholder')}
                className="text-foreground placeholder:text-muted-foreground/70 flex-1 bg-transparent text-[13.5px] outline-none"
              />
              <kbd className="border-border bg-muted text-muted-foreground rounded border px-1.5 py-0.5 font-mono text-[10px]">
                ESC
              </kbd>
            </div>

            <div ref={listRef} className="scrollbar-sleek max-h-[380px] overflow-y-auto p-1.5">
              {filtered.length === 0 ? (
                <div className="text-muted-foreground py-10 text-center text-xs">{t('palette.empty')}</div>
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
              <span>{t('palette.footerHint')}</span>
              <span>{t('palette.resultCount', { count: filtered.length })}</span>
            </div>
          </>
        )}
      </div>
    </div>
  )
}
