import { type CSSProperties, useEffect, useMemo, useState } from 'react'
import {
  FolderOpen,
  Globe,
  Loader2,
  MessageSquare,
  Plus,
  Terminal,
} from 'lucide-react'
import { ChatView } from '@/components/chat/ChatView'
import { Overview, type OpenPayload } from '@/components/overview/Overview'
import { isSignalState, StatusDot } from '@/components/StatusDot'
import { TerminalView } from '@/components/terminal/TerminalView'
import { BrowserView } from '@/components/wm/BrowserView'
import { FilesView } from '@/components/wm/FilesView'
import { PaneGrid } from '@/components/wm/PaneGrid'
import { TmuxStatusBar } from '@/components/wm/TmuxStatusBar'
import { useQuickTerminal } from '@/hooks/useQuickTerminal'
import {
  buildNodes,
  effectiveSessionProvider,
  emptyLabels,
  nodeName,
  nodeOrder,
  sessKey,
  sessName,
  sessionSupportsChatToggle,
  type NodeView,
} from '@/lib/kore'
import type { TabDragPayload } from '@/lib/pane/dnd'
import { paneStore, tabTitle, usePaneState } from '@/lib/pane/store'
import { PANE_COMPACT_GAP, PANE_GAP, PANE_MIN_H, PANE_MIN_W, PANE_TABLET_MIN_W, type GroupRect } from '@/lib/pane/tree'
import type { DropZone, PaneTab, TabGroup } from '@/lib/pane/types'
import { useRosterCtx } from '@/lib/roster-context'
import { kPost } from '@/lib/api'
import { effectiveState, useSeenVersion } from '@/lib/seen'
import { openProjectFiles } from '@/lib/session-actions'
import { onThemeIdChange } from '@/lib/term/settings'
import { relativeLuminance, resolveTerminalSurface } from '@/lib/term/themes'
import type { Session } from '@/lib/types'
import { cn } from '@/lib/utils'
import { NewTabPopover } from './NewTabPopover'
import { TabGroupHeaderStrip } from './TabGroupHeaderStrip'

export interface TabGroupPanelProps {
  group: TabGroup
  tabs: Record<string, PaneTab>
  rect: GroupRect
  isFocused: boolean
  groupCount: number
  zoomed: boolean
  hidden: boolean
  mobile?: boolean
  onOpenMobileMenu?: () => void
  mobileHasAlert?: 'waiting' | 'done' | null
  reserveLeftSpacer?: boolean
  dragActive?: boolean
  dropZone?: DropZone | null
  onGroupDragOver?: (groupId: string, e: React.DragEvent<HTMLDivElement>) => void
  onGroupDrop?: (groupId: string, e: React.DragEvent<HTMLDivElement>) => void
  onTabDragStart?: (payload: TabDragPayload) => void
  onTabDragEnd?: () => void
}

function useIsCoarsePointer(): boolean {
  const [coarse, setCoarse] = useState(() => {
    try {
      return matchMedia('(pointer: coarse)').matches
    } catch {
      return false
    }
  })
  useEffect(() => {
    try {
      const mq = matchMedia('(pointer: coarse)')
      const onChange = () => setCoarse(mq.matches)
      mq.addEventListener('change', onChange)
      return () => mq.removeEventListener('change', onChange)
    } catch {
      return undefined
    }
  }, [])
  return coarse
}

function dropOverlayStyle(zone: DropZone): CSSProperties {
  switch (zone) {
    case 'left':
      return { top: 4, left: 4, width: 'calc(50% - 6px)', height: 'calc(100% - 8px)' }
    case 'right':
      return { top: 4, left: 'calc(50% + 2px)', width: 'calc(50% - 6px)', height: 'calc(100% - 8px)' }
    case 'top':
      return { top: 4, left: 4, width: 'calc(100% - 8px)', height: 'calc(50% - 6px)' }
    case 'bottom':
      return { top: 'calc(50% + 2px)', left: 4, width: 'calc(100% - 8px)', height: 'calc(50% - 6px)' }
    case 'center':
      return { top: 4, left: 4, width: 'calc(100% - 8px)', height: 'calc(100% - 8px)' }
  }
}

function SplitPaneLanding({ groupId }: { groupId: string }) {
  useSeenVersion()
  const { roster, fetchedAt } = useRosterCtx()
  const [openingFiles, setOpeningFiles] = useState(false)
  const quickTerm = useQuickTerminal()

  const prefix = roster?.prefix || 'kore-'
  const labels = roster?.labels || emptyLabels
  const nodes = useMemo<Record<string, NodeView>>(() => buildNodes(roster?.nodes || []), [roster])
  const sessions = useMemo(() => {
    const list = roster?.sessions || []
    return [...list].sort((a, b) => {
      const na = nodeOrder(a.node_ip, nodes)
      const nb = nodeOrder(b.node_ip, nodes)
      return na < nb ? -1 : na > nb ? 1 : 0
    })
  }, [roster, nodes])
  const visible = paneStore.visibleSessionKeys()
  const contextTab = paneStore.contextSessionTab(groupId)
  const contextSession = contextTab
    ? sessions.find((s) => s.node_ip === contextTab.node_ip && s.name === contextTab.name) || null
    : null

  const targetChatSession =
    (contextSession && (contextSession.runtime === 'structured' || sessionSupportsChatToggle(contextSession))
      ? contextSession
      : null) ||
    sessions.find((s) => s.runtime === 'structured' || sessionSupportsChatToggle(s)) ||
    null
  const targetChatName = targetChatSession ? sessName(targetChatSession, labels, prefix) : null
  const termTarget = quickTerm.resolveTarget({ contextSession })

  const openSession = (s: Session, kind?: 'chat' | 'terminal') => {
    paneStore.openSession(
      {
        node_ip: s.node_ip,
        name: s.name,
        writable: s.writable,
        label: sessName(s, labels, prefix),
        node: nodeName(s.node_ip, nodes, labels),
        provider: effectiveSessionProvider(s),
        runtime: s.runtime,
        chatCapable: sessionSupportsChatToggle(s),
        cwd: s.live_cwd || s.cwd,
        kind: s.runtime === 'structured' ? 'chat' : kind,
      },
      { groupId },
    )
  }

  const openDefaultFiles = async () => {
    const selfIp = Object.values(nodes).find((n) => n.self)?.ip || Object.keys(nodes)[0] || ''
    const targetIp = contextSession?.node_ip || targetChatSession?.node_ip || selfIp
    if (!targetIp) return
    const targetNodeName = nodeName(targetIp, nodes, labels)
    const fallbackCwd =
      contextSession?.node_ip === targetIp
        ? contextSession.live_cwd || contextSession.cwd
        : targetChatSession?.node_ip === targetIp
          ? targetChatSession.live_cwd || targetChatSession.cwd
          : ''
    setOpeningFiles(true)
    try {
      await openProjectFiles({
        nodeIp: targetIp,
        cwd: fallbackCwd,
        nodeName: targetNodeName,
        groupId,
      })
    } finally {
      setOpeningFiles(false)
    }
  }

  return (
    <div className="bg-card absolute inset-0 flex flex-col items-center overflow-y-auto px-5 py-8">
      <div className="min-h-2 shrink grow-0 basis-[10vh]" />
      <div className="border-border/65 bg-background/50 dark:border-white/[0.08] flex w-[min(468px,100%)] shrink-0 flex-col gap-4 rounded-[20px] border p-5 shadow-xs">
        <div className="flex items-center justify-between">
          <div>
            <div className="text-foreground text-[15px] font-semibold tracking-tight">空工作面板</div>
            <div className="text-muted-foreground mt-0.5 text-[12.5px]">
              打开对话、终端、预览或文件，快速开始工作
            </div>
          </div>
        </div>

        <div className="grid grid-cols-2 gap-2.5">
          {targetChatSession ? (
            <button
              type="button"
              onClick={() => openSession(targetChatSession, 'chat')}
              className="bg-card hover:bg-accent/70 border-border/65 dark:border-white/[0.08] flex items-center gap-2.5 rounded-2xl border px-3 py-2.5 text-left transition-colors"
            >
              <span className="bg-[var(--claude)]/12 text-[var(--claude)] flex size-8 shrink-0 items-center justify-center rounded-full">
                <MessageSquare className="size-4" />
              </span>
              <span className="min-w-0">
                <span className="block text-[13.5px] font-medium">对话</span>
                <span className="text-muted-foreground block truncate text-xs">
                  {`对话 · ${targetChatName}`}
                </span>
              </span>
            </button>
          ) : (
            <NewTabPopover
              groupId={groupId}
              initialAdvanced
              trigger={
                <button
                  type="button"
                  className="bg-card hover:bg-accent/70 border-border/65 dark:border-white/[0.08] flex items-center gap-2.5 rounded-2xl border px-3 py-2.5 text-left transition-colors"
                >
                  <span className="bg-[var(--claude)]/12 text-[var(--claude)] flex size-8 shrink-0 items-center justify-center rounded-full">
                    <MessageSquare className="size-4" />
                  </span>
                  <span className="min-w-0">
                    <span className="block text-[13.5px] font-medium">对话</span>
                    <span className="text-muted-foreground block truncate text-xs">新建 Agent 对话</span>
                  </span>
                </button>
              }
            />
          )}

          <button
            type="button"
            disabled={quickTerm.busy}
            onClick={() => void quickTerm.spawn({ groupId, contextSession })}
            className="bg-card hover:bg-accent/70 border-border/65 dark:border-white/[0.08] flex items-center gap-2.5 rounded-2xl border px-3 py-2.5 text-left transition-colors disabled:opacity-60"
          >
            <span className="bg-ok-bg text-ok flex size-8 shrink-0 items-center justify-center rounded-full">
              {quickTerm.busy ? (
                <Loader2 className="size-4 animate-spin" />
              ) : (
                <Terminal className="size-4" />
              )}
            </span>
            <span className="min-w-0">
              <span className="block text-[13.5px] font-medium">终端</span>
              <span className="text-muted-foreground block truncate text-xs">
                {quickTerm.busy
                  ? '正在启动新终端…'
                  : termTarget.nodeIp
                    ? `新开 Shell · ${termTarget.cwdBase}`
                    : '新开独立终端'}
              </span>
            </span>
          </button>

          <button
            type="button"
            onClick={() => paneStore.openBrowser('', { groupId })}
            className="bg-card hover:bg-accent/70 border-border/65 dark:border-white/[0.08] flex items-center gap-2.5 rounded-2xl border px-3 py-2.5 text-left transition-colors"
          >
            <span className="bg-info-bg text-info flex size-8 shrink-0 items-center justify-center rounded-full">
              <Globe className="size-4" />
            </span>
            <span className="min-w-0">
              <span className="block text-[13.5px] font-medium">浏览器</span>
              <span className="text-muted-foreground block truncate text-xs">本地端口预览</span>
            </span>
          </button>

          <button
            type="button"
            disabled={openingFiles}
            onClick={openDefaultFiles}
            className="bg-card hover:bg-accent/70 border-border/65 dark:border-white/[0.08] flex items-center gap-2.5 rounded-2xl border px-3 py-2.5 text-left transition-colors disabled:opacity-60"
          >
            <span className="bg-brand-bg text-brand flex size-8 shrink-0 items-center justify-center rounded-full">
              {openingFiles ? (
                <Loader2 className="size-4 animate-spin" />
              ) : (
                <FolderOpen className="size-4" />
              )}
            </span>
            <span className="min-w-0">
              <span className="block text-[13.5px] font-medium">文件</span>
              <span className="text-muted-foreground block truncate text-xs">浏览远程目录</span>
            </span>
          </button>
        </div>

        {sessions.length > 0 && (
          <div className="flex flex-col gap-1.5">
            <div className="text-muted-foreground px-1 text-xs font-medium">快速打开会话</div>
            <div className="scrollbar-sleek flex max-h-[220px] flex-col gap-0.5 overflow-y-auto">
              {sessions.slice(0, 12).map((s) => {
                const st = effectiveState(s, visible, fetchedAt)
                const isStructured = s.runtime === 'structured'
                const canChat = isStructured || sessionSupportsChatToggle(s)
                return (
                  <div
                    key={sessKey(s)}
                    className="hover:bg-accent/70 flex h-9 items-center gap-2 rounded-xl px-2.5 transition-colors"
                  >
                    <button
                      type="button"
                      onClick={() => openSession(s)}
                      className="flex min-w-0 flex-1 items-center gap-2 text-left"
                    >
                      {isSignalState(st) ? (
                        <StatusDot state={st} />
                      ) : !canChat ? (
                        <Terminal className="size-3.5 shrink-0 text-muted-foreground/65" />
                      ) : (
                        <MessageSquare className="size-3.5 shrink-0 text-muted-foreground/65" />
                      )}
                      <span className="text-foreground min-w-0 truncate text-[13px]">
                        {sessName(s, labels, prefix)}
                      </span>
                      <span className="text-muted-foreground shrink-0 text-xs">
                        {nodeName(s.node_ip, nodes, labels)}
                      </span>
                    </button>
                    <div className="flex shrink-0 items-center gap-1">
                      {canChat && (
                        <button
                          type="button"
                          onClick={() => openSession(s, 'chat')}
                          className="text-muted-foreground hover:bg-card hover:text-foreground rounded-full px-2.5 py-1 text-xs transition-colors"
                        >
                          对话
                        </button>
                      )}
                      {!isStructured && (
                        <button
                          type="button"
                          onClick={() => openSession(s, 'terminal')}
                          className="text-muted-foreground hover:bg-card hover:text-foreground rounded-full px-2.5 py-1 text-xs transition-colors"
                        >
                          终端
                        </button>
                      )}
                    </div>
                  </div>
                )
              })}
            </div>
          </div>
        )}

        <NewTabPopover
          groupId={groupId}
          trigger={
            <button
              type="button"
              className="border-border/80 hover:bg-accent/70 text-muted-foreground hover:text-foreground flex h-9 items-center justify-center gap-1.5 rounded-full border border-dashed text-[13px] font-medium transition-colors"
            >
              <Plus className="size-4" />
              新建终端 / Agent 会话
            </button>
          }
        />
      </div>
    </div>
  )
}

function RetainedTabBody({
  group,
  tabs,
  effectiveFocused,
  hidden,
  mobile,
  reloadKeys,
  onProgramBgChange,
}: {
  group: TabGroup
  tabs: Record<string, PaneTab>
  effectiveFocused: boolean
  hidden: boolean
  mobile: boolean
  reloadKeys: Record<string, number>
  onProgramBgChange?: (tabId: string, bgHex: string | null) => void
}) {
  const { roster, refresh } = useRosterCtx()
  const prefix = roster?.prefix || 'kore-'
  const labels = roster?.labels || emptyLabels

  const [visitedIds, setVisitedIds] = useState<string[]>(() =>
    group.activeTabId ? [group.activeTabId] : [],
  )
  const [visitedModes, setVisitedModes] = useState<Record<string, { chat?: boolean; terminal?: boolean }>>({})

  // Keep visited list & per-tab visited chat/terminal modes synchronized for instant in-place toggling.
  useEffect(() => {
    setVisitedIds((prev) => {
      const liveSet = new Set(group.tabIds)
      const filtered = prev.filter((id) => liveSet.has(id))
      if (group.activeTabId && liveSet.has(group.activeTabId) && !filtered.includes(group.activeTabId)) {
        filtered.push(group.activeTabId)
      }
      if (filtered.length === prev.length && filtered.every((id, i) => id === prev[i])) {
        return prev
      }
      return filtered
    })
    setVisitedModes((prev) => {
      const active = group.activeTabId ? tabs[group.activeTabId] : null
      const liveSet = new Set(group.tabIds)
      let changed = false
      const next: Record<string, { chat?: boolean; terminal?: boolean }> = {}
      for (const [id, m] of Object.entries(prev)) {
        if (liveSet.has(id)) next[id] = m
        else changed = true
      }
      if (active && (active.kind === 'chat' || active.kind === 'terminal')) {
        const cur = next[active.id] || {}
        if (!cur[active.kind]) {
          next[active.id] = { ...cur, [active.kind]: true }
          changed = true
        }
      }
      return changed ? next : prev
    })
  }, [group.tabIds, group.activeTabId, tabs])

  if (group.tabIds.length === 0) {
    return <SplitPaneLanding groupId={group.id} />
  }

  const mountedSet = new Set(visitedIds)
  if (group.activeTabId) mountedSet.add(group.activeTabId)

  const handleOverviewOpen = (p: OpenPayload) => {
    paneStore.openSession(
      {
        node_ip: p.session.node_ip,
        name: p.session.name,
        writable: p.session.writable,
        label: p.labels.sessions[p.session.node_ip + '/' + p.session.name]?.name,
        node: nodeName(p.session.node_ip, p.nodes, p.labels),
        provider: effectiveSessionProvider(p.session),
        runtime: p.session.runtime,
        chatCapable: sessionSupportsChatToggle(p.session),
        kind: p.session.runtime === 'structured' ? 'chat' : undefined,
        defaultKind: p.session.default_view,
      },
      { groupId: group.id },
    )
  }

  return (
    <>
      {group.tabIds.map((tabId) => {
        if (!mountedSet.has(tabId)) return null
        const tab = tabs[tabId]
        if (!tab) return null
        const isActive = group.activeTabId === tabId
        const tabVisible = !hidden && isActive

        let content: React.ReactNode = null
        if (tab.kind === 'chat' || tab.kind === 'terminal') {
          const session = roster?.sessions?.find(
            (s) => s.node_ip === tab.node_ip && s.name === tab.name,
          )
          const provider = session ? effectiveSessionProvider(session) : tab.provider
          const runtime = session?.runtime || tab.runtime || 'tmux'
          const isStructured = runtime === 'structured'
          const writable = session ? session.writable : tab.writable
          const showChat = isStructured || tab.kind === 'chat'
          const chatVisible = tabVisible && showChat
          const termVisible = tabVisible && !showChat
          const modes = visitedModes[tab.id] || {}
          const mountChat = showChat || Boolean(modes.chat)
          const mountTerminal = !isStructured && (!showChat || Boolean(modes.terminal))
          const reloadKey = reloadKeys[tab.id] || 0
          const termWindow = tab.kind === 'terminal' ? tab.window : undefined
          const termPane = tab.kind === 'terminal' ? tab.pane : undefined
          const chatPane = session?.pane_id || (tab.kind === 'chat' ? tab.pane : undefined)
          const statusBar =
            runtime === 'tmux' ? (
              <TmuxStatusBar
                winId={tab.id}
                nodeIp={tab.node_ip}
                name={tab.name}
                label={tabTitle(tab, labels, prefix)}
                window={termWindow}
              />
            ) : null

          const handleWake = session
            ? async () => {
                await kPost('wake', {
                  node_ip: session.node_ip,
                  name: session.name,
                })
                refresh()
              }
            : undefined

          content = (
            <>
              {mountChat && (
                <div
                  className={cn(
                    'absolute inset-0',
                    chatVisible ? 'visible z-10' : 'invisible pointer-events-none z-0',
                  )}
                >
                  <ChatView
                    nodeIp={tab.node_ip}
                    name={tab.name}
                    writable={writable}
                    provider={provider}
                    runtime={runtime}
                    pane={chatPane}
                    sessionState={session?.state}
                    boundSessionId={session?.bound_session_id}
                    onWake={handleWake}
                    active={effectiveFocused && isActive && showChat}
                    visible={chatVisible}
                    onSwitchToTerminal={() => paneStore.setTabMode(tab.id, 'terminal')}
                    onHandoffComplete={(newName) => {
                      refresh()
                      paneStore.openSession(
                        {
                          node_ip: tab.node_ip,
                          name: newName,
                          writable: true,
                          node: tab.node,
                          kind: 'chat',
                        },
                        { groupId: group.id },
                      )
                    }}
                    onOpenFile={(rawPath) => {
                      const cwdBase = (session?.live_cwd || session?.cwd || tab.cwd || '').replace(/\/+$/, '')
                      const absPath = rawPath.startsWith('/')
                        ? rawPath
                        : cwdBase
                          ? `${cwdBase}/${rawPath.replace(/^\.\//, '')}`
                          : rawPath
                      const parentDir = absPath.slice(0, absPath.lastIndexOf('/')) || '/'
                      const rootDir =
                        cwdBase && absPath.startsWith(cwdBase + '/') ? cwdBase : parentDir
                      paneStore.openFiles(
                        {
                          node_ip: tab.node_ip,
                          root: rootDir,
                          path: rootDir,
                          nodeName: tab.node,
                          selectedFile: absPath,
                        },
                        { groupId: group.id, split: 'right' },
                      )
                    }}
                  />
                </div>
              )}
              {mountTerminal && (
                <div
                  className={cn(
                    'absolute inset-0',
                    termVisible ? 'visible z-10' : 'invisible pointer-events-none z-0',
                  )}
                >
                  {termWindow != null && termPane == null ? (
                    <PaneGrid
                      key={reloadKey}
                      winId={tab.id}
                      nodeIp={tab.node_ip}
                      name={tab.name}
                      window={termWindow}
                      writable={writable}
                      focused={effectiveFocused && isActive && !showChat}
                      visible={termVisible}
                      mobile={mobile}
                      statusBar={statusBar}
                    />
                  ) : (
                    <TerminalView
                      nodeIp={tab.node_ip}
                      name={tab.name}
                      writable={writable}
                      winId={tab.id}
                      window={termWindow}
                      pane={termPane}
                      focused={effectiveFocused && isActive && !showChat}
                      visible={termVisible}
                      cwd={session?.live_cwd || session?.cwd || tab.cwd}
                      sessionState={session?.state}
                      provider={session?.detected_provider || session?.provider}
                      boundSessionId={session?.bound_session_id}
                      onWake={handleWake}
                      onProgramBgChange={(bg) => onProgramBgChange?.(tab.id, bg)}
                      mobile={mobile}
                      reloadKey={reloadKey}
                      statusBar={statusBar}
                    />
                  )}
                </div>
              )}
            </>
          )
        } else if (tab.kind === 'browser') {
          content = (
            <BrowserView
              winId={tab.id}
              url={tab.url}
              onUrlChange={(u) => paneStore.updateTab(tab.id, { url: u })}
            />
          )
        } else if (tab.kind === 'files') {
          content = (
            <FilesView
              winId={tab.id}
              nodeIp={tab.node_ip}
              root={tab.root}
              path={tab.path}
              nodeName={tab.nodeName}
              selectedFile={tab.selectedFile}
              mobile={mobile}
            />
          )
        } else {
          content = (
            <div className="bg-background absolute inset-0 overflow-hidden">
              <Overview onOpen={handleOverviewOpen} />
            </div>
          )
        }

        return (
          <div
            key={tabId}
            className={cn(
              'absolute inset-0',
              isActive ? 'visible z-10' : 'invisible pointer-events-none z-0',
            )}
          >
            {content}
          </div>
        )
      })}
    </>
  )
}

export function TabGroupPanel({
  group,
  tabs,
  rect,
  isFocused,
  groupCount,
  zoomed,
  hidden,
  mobile = false,
  onOpenMobileMenu,
  mobileHasAlert = null,
  reserveLeftSpacer = false,
  dragActive = false,
  dropZone = null,
  onGroupDragOver,
  onGroupDrop,
  onTabDragStart,
  onTabDragEnd,
}: TabGroupPanelProps) {
  const pane = usePaneState()
  const isCoarsePointer = useIsCoarsePointer()
  const isTouchOrMobile = mobile || isCoarsePointer
  const [reloadKeys, setReloadKeys] = useState<Record<string, number>>({})
  const [programBgByTab, setProgramBgByTab] = useState<Record<string, string | null>>({})
  const [termAppearance, setTermAppearance] = useState<'light' | 'dark'>(
    () => resolveTerminalSurface().appearance,
  )

  useEffect(() => {
    const sync = () => setTermAppearance(resolveTerminalSurface().appearance)
    sync()
    return onThemeIdChange(sync)
  }, [])

  const singlePane = groupCount <= 1
  const effectiveFocused = isFocused && !hidden
  const activeTab = group.activeTabId ? tabs[group.activeTabId] ?? null : null
  const activeProgramBg = activeTab ? programBgByTab[activeTab.id] ?? null : null
  const paneGap = pane.density === 'compact' ? PANE_COMPACT_GAP : PANE_GAP
  const effectiveMinW = rect.w < 640 ? PANE_TABLET_MIN_W : PANE_MIN_W
  const canSplitRow = mobile || rect.w >= 2 * effectiveMinW + paneGap
  const canSplitCol = mobile || rect.h >= 2 * PANE_MIN_H + paneGap

  const fillEnabled = Boolean(pane.fillProgramColors) && pane.fillProgramColors !== 'off'
  const applyProgramBg =
    activeTab?.kind === 'terminal' && activeProgramBg && fillEnabled
      ? activeProgramBg
      : null

  const cardSurfaceTone: 'dark' | 'light' = applyProgramBg
    ? relativeLuminance(applyProgramBg) < 0.45
      ? 'dark'
      : 'light'
    : activeTab?.kind === 'terminal'
      ? termAppearance
      : typeof document !== 'undefined' && document.documentElement.classList.contains('dark')
        ? 'dark'
        : 'light'

  const surfaceClassName =
    activeTab?.kind === 'terminal'
      ? 'bg-[var(--term-bg)]'
      : activeTab?.kind === 'overview'
        ? 'bg-card'
        : 'bg-chat-canvas'

  const handleProgramBgChange = (tabId: string, bgHex: string | null) => {
    setProgramBgByTab((prev) => (prev[tabId] === bgHex ? prev : { ...prev, [tabId]: bgHex }))
  }

  const handleReloadTerminal = (tabId: string) => {
    setProgramBgByTab((prev) => (prev[tabId] == null ? prev : { ...prev, [tabId]: null }))
    setReloadKeys((prev) => ({ ...prev, [tabId]: (prev[tabId] || 0) + 1 }))
  }

  const headerFilled = Boolean(pane.fillIncludeHeader && applyProgramBg && !mobile)

  return (
    <div
      data-pane-card=""
      data-active-pane={effectiveFocused ? '' : undefined}
      data-single-pane={singlePane ? '' : undefined}
      data-pane-zoomed={zoomed ? '' : undefined}
      data-unfocused-split-group={groupCount > 1 && !isFocused ? 'true' : undefined}
      style={{ left: rect.x, top: rect.y, width: rect.w, height: rect.h }}
      onPointerDownCapture={() => !hidden && paneStore.focusGroup(group.id)}
      onFocusCapture={() => !hidden && paneStore.focusGroup(group.id)}
      onDragOver={(e) => onGroupDragOver?.(group.id, e)}
      onDrop={(e) => onGroupDrop?.(group.id, e)}
      className={cn(
        'group/pane absolute flex min-h-0 min-w-0 flex-col overflow-hidden',
        mobile ? 'bg-background rounded-none border-0' : 'bg-transparent',
        hidden ? 'invisible pointer-events-none z-0' : 'z-10',
      )}
    >
      <TabGroupHeaderStrip
        group={group}
        tabs={tabs}
        isFocused={effectiveFocused}
        groupCount={groupCount}
        zoomed={zoomed}
        mobile={mobile}
        paneWidth={rect.w}
        onOpenMobileMenu={onOpenMobileMenu}
        mobileHasAlert={mobileHasAlert}
        reserveLeftSpacer={reserveLeftSpacer}
        compact={!mobile && (pane.density === 'compact' || (!zoomed && rect.y > 0))}
        canSplitRow={canSplitRow}
        canSplitCol={canSplitCol}
        programBg={pane.fillIncludeHeader ? applyProgramBg : null}
        onReloadTerminal={handleReloadTerminal}
        onTabDragStart={onTabDragStart}
        onTabDragEnd={onTabDragEnd}
      />

      <div
        data-focused={!mobile && groupCount > 1 && effectiveFocused ? 'true' : undefined}
        data-surface-tone={cardSurfaceTone}
        style={
          applyProgramBg
            ? ({ backgroundColor: applyProgramBg, '--term-bg': applyProgramBg } as CSSProperties)
            : undefined
        }
        className={cn(
          'relative flex min-h-0 flex-1 flex-col overflow-hidden',
          surfaceClassName,
          !mobile &&
            (pane.density === 'compact'
              ? 'agy-inset-card rounded-[4px]'
              : 'agy-inset-card rounded-[10px]'),
          headerFilled && 'rounded-t-none',
        )}
      >
        <div className="relative min-h-0 flex-1 overflow-hidden">
          <RetainedTabBody
            group={group}
            tabs={tabs}
            effectiveFocused={effectiveFocused}
            hidden={hidden}
            mobile={isTouchOrMobile}
            reloadKeys={reloadKeys}
            onProgramBgChange={handleProgramBgChange}
          />
        </div>

        {/* Transparent drag shield during active Kore drags so xterm/iframes never swallow drops */}
        {dragActive && !hidden && <div className="absolute inset-0 z-30" aria-hidden="true" />}

        {/* 5-zone translucent blue drop overlay */}
        {dropZone && !hidden && (
          <div
            aria-hidden="true"
            className="tab-drop-overlay"
            style={dropOverlayStyle(dropZone)}
          >
            <span className="tab-drop-overlay__label">
              {dropZone === 'center' ? '放入此面板' : '新建分屏'}
            </span>
          </div>
        )}
      </div>
    </div>
  )
}
