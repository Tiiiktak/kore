import { useEffect, useMemo, useRef, useState } from 'react'
import {
  ArrowDown,
  ArrowUp,
  ChevronRight,
  Copy,
  FolderOpen,
  Globe,
  Layers,
  Pencil,
  Plus,
  Server,
  Terminal,
  Trash2,
  X,
} from 'lucide-react'
import { toast } from 'sonner'
import {
  describeWindowPanels,
  getFloatingLayers,
  getWindowBlockIds,
  groupSessionsByHostNode,
  type BlockRuntimeMeta,
  type ObjectModelState,
} from '@/core/objectModel'
import type { ProgramStatusStateKind, WindowView } from '@/core/protocol'
import { appStore, useAppStore } from '@/core/store'
import { useI18n } from '@/core/useI18n'
import { cn } from '@/core/utils'
import { StackedPanelIcons } from '@/components/icons/StackedPanelIcons'
import { StatusDot, isSignalState } from '@/components/icons/StatusDot'

const DRAG_WIN_MIME = 'application/x-kore-window'

const STATE_RANK: Record<ProgramStatusStateKind, number> = {
  blocked: 4,
  error: 3,
  working: 2,
  done: 1,
  idle: 0,
}

type ContextMenuPayload =
  | { kind: 'session'; sessionId: string; label: string; host?: string }
  | {
      kind: 'window'
      sessionId: string
      windowId: string
      label: string
      index: number
      total: number
      cwd?: string
      focusedBlockId?: string
    }

type ContextMenuState = ContextMenuPayload & { x: number; y: number }

type InlineEditState =
  | { kind: 'session'; sessionId: string; value: string }
  | { kind: 'window'; sessionId: string; windowId: string; value: string }

function mapDotState(st: ProgramStatusStateKind): string {
  switch (st) {
    case 'blocked':
      return 'waiting'
    case 'error':
      return 'error'
    case 'working':
      return 'busy'
    case 'done':
      return 'done'
    default:
      return 'idle'
  }
}

function windowStatusSummary(
  win: WindowView,
  blockMeta: Record<string, BlockRuntimeMeta>,
): { topState: ProgramStatusStateKind; unread: boolean; blockCount: number; floatingCount: number } {
  const blockIds = getWindowBlockIds(win)
  let topState: ProgramStatusStateKind = 'idle'
  let unread = false
  for (const bid of blockIds) {
    const meta = blockMeta[bid]
    if (!meta) continue
    if (meta.unread) unread = true
    if (STATE_RANK[meta.activityState] > STATE_RANK[topState]) {
      topState = meta.activityState
    }
  }
  return {
    topState,
    unread,
    blockCount: blockIds.length,
    floatingCount: getFloatingLayers(win).length,
  }
}

export function SidebarSessionTree({
  model,
  searchQuery,
  mobileHome,
  hostLabel,
  onAfterSelect,
}: {
  model: ObjectModelState
  searchQuery: string
  mobileHome: boolean
  hostLabel: string
  onAfterSelect?: () => void
}) {
  const snap = useAppStore()
  const { t } = useI18n()
  const [collapsedNodes, setCollapsedNodes] = useState<Record<string, boolean>>({})
  const [collapsedSessions, setCollapsedSessions] = useState<Record<string, boolean>>({})
  const [creatingNodeKey, setCreatingNodeKey] = useState<string | null>(null)
  const [switchingProfileId, setSwitchingProfileId] = useState<string | null>(null)
  const [contextMenu, setContextMenu] = useState<ContextMenuState | null>(null)
  const [inlineEdit, setInlineEdit] = useState<InlineEditState | null>(null)
  const [dropTargetWinId, setDropTargetWinId] = useState<string | null>(null)
  const menuRef = useRef<HTMLDivElement>(null)
  const editInputRef = useRef<HTMLInputElement>(null)
  const q = searchQuery.trim().toLowerCase()

  useEffect(() => {
    if (!contextMenu) return
    const onDown = (e: MouseEvent) => {
      if (menuRef.current && !menuRef.current.contains(e.target as Node)) setContextMenu(null)
    }
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') setContextMenu(null)
    }
    window.addEventListener('mousedown', onDown)
    window.addEventListener('keydown', onKey)
    return () => {
      window.removeEventListener('mousedown', onDown)
      window.removeEventListener('keydown', onKey)
    }
  }, [contextMenu])

  useEffect(() => {
    if (!inlineEdit) return
    const timer = window.setTimeout(() => {
      editInputRef.current?.focus()
      editInputRef.current?.select()
    }, 10)
    return () => window.clearTimeout(timer)
  }, [inlineEdit?.kind, inlineEdit?.sessionId, inlineEdit?.kind === 'window' ? inlineEdit.windowId : ''])

  const providerByBlockId = useMemo(() => {
    const map = new Map<string, string>()
    for (const s of snap.roster?.sessions ?? []) {
      const prov = s.detected_provider || s.provider || s.fg_process || s.command
      if (prov) {
        if (s.entity_id) map.set(s.entity_id, prov)
        map.set(s.name, prov)
      }
    }
    return map
  }, [snap.roster?.sessions])

  const activeProfile = snap.profiles.find((p) => p.id === snap.activeProfileId)
  const localStatus: 'online' | 'connecting' | 'offline' =
    snap.wsState === 'open'
      ? 'online'
      : snap.wsState === 'connecting' || snap.wsState === 'reconnecting'
        ? 'connecting'
        : 'offline'

  const hostGroups = useMemo(
    () =>
      groupSessionsByHostNode({
        model,
        localLabel: hostLabel || activeProfile?.name || t('sidebar.localNode'),
        localSubtitle: activeProfile?.baseUrl.replace(/^https?:\/\//, '').replace(/\/+$/, ''),
        localStatus,
        savedProfiles: snap.profiles,
        activeProfileId: snap.activeProfileId,
        searchQuery,
      }),
    [model, hostLabel, activeProfile, localStatus, snap.profiles, snap.activeProfileId, searchQuery, t],
  )

  const handleNewSession = async (nodeKey: string, targetHost?: string) => {
    if (creatingNodeKey) return
    setCreatingNodeKey(nodeKey)
    try {
      const ok = await appStore.createSession({ host: targetHost })
      if (ok) onAfterSelect?.()
      else toast.error(t('sidebar.createSessionFailed'))
    } finally {
      setCreatingNodeKey(null)
    }
  }

  const handleSwitchProfile = async (profileId: string) => {
    if (switchingProfileId) return
    setSwitchingProfileId(profileId)
    try {
      const ok = await appStore.switchProfile(profileId)
      if (!ok) toast.error(t('sidebar.switchNodeFailed'))
    } finally {
      setSwitchingProfileId(null)
    }
  }

  const commitInlineEdit = async () => {
    const cur = inlineEdit
    setInlineEdit(null)
    if (!cur) return
    const next = cur.value.trim()
    if (!next) return
    try {
      if (cur.kind === 'session') {
        await appStore.renameSession(cur.sessionId, next)
      } else {
        await appStore.renameWindow(cur.sessionId, cur.windowId, next)
      }
    } catch {
      toast.error(t('sidebar.renameFailed'))
    }
  }

  const openContextAt = (e: React.MouseEvent, menu: ContextMenuPayload) => {
    e.preventDefault()
    e.stopPropagation()
    const x = Math.min(e.clientX, Math.max(8, window.innerWidth - 204))
    const y = Math.min(e.clientY, Math.max(8, window.innerHeight - 260))
    setContextMenu({ ...menu, x, y })
  }

  if (hostGroups.length === 0) {
    return (
      <div className="flex flex-col items-center gap-2 px-3 py-8 text-center">
        <div className="text-muted-foreground text-xs">{t('sidebar.noMatchingTree')}</div>
      </div>
    )
  }

  return (
    <div data-hierarchy-tree="node-session-tab" className="flex flex-col gap-2.5">
      {hostGroups.map((nodeGroup) => {
        const isNodeCollapsed = Boolean(collapsedNodes[nodeGroup.nodeKey]) && !q
        const isSavedProfile = Boolean(nodeGroup.profileId)
        const isSwitching = switchingProfileId === nodeGroup.profileId
        const isCreating = creatingNodeKey === nodeGroup.nodeKey

        const dotClass =
          nodeGroup.status === 'online'
            ? 'bg-[var(--ok)]'
            : nodeGroup.status === 'connecting'
              ? 'bg-[var(--warn)] kore-blink'
              : 'bg-muted-foreground/45'

        const statusTitle =
          nodeGroup.status === 'online'
            ? t('sidebar.online')
            : nodeGroup.status === 'connecting'
              ? t('sidebar.connecting')
              : t('sidebar.offline')

        return (
          <section
            key={nodeGroup.nodeKey}
            data-host-node-group={nodeGroup.nodeKey}
            className="flex flex-col gap-1"
          >
            {/* Level 1: Host Node Header */}
            <div className="group/node flex items-center gap-1 rounded-[7px] px-1 py-0.5 transition-colors hover:bg-[var(--onyx-selected)]/45">
              {isSavedProfile ? (
                <button
                  type="button"
                  disabled={isSwitching}
                  onClick={() => nodeGroup.profileId && void handleSwitchProfile(nodeGroup.profileId)}
                  title={t('sidebar.switchNode')}
                  className="text-muted-foreground hover:text-foreground flex min-w-0 flex-1 items-center gap-1.5 text-left text-[11px] font-semibold tracking-wide cursor-pointer disabled:opacity-50"
                >
                  <span className={cn('size-1.5 shrink-0 rounded-full', dotClass)} title={statusTitle} aria-hidden />
                  <Server className="size-3 shrink-0 opacity-70" />
                  <span className="truncate">{nodeGroup.label}</span>
                  <span className="bg-foreground/[0.06] text-muted-foreground ml-auto shrink-0 rounded-full px-1.5 py-0.2 text-[9.5px] font-normal">
                    {isSwitching ? t('sidebar.switchingNode') : t('sidebar.savedServer')}
                  </span>
                </button>
              ) : (
                <>
                  <button
                    type="button"
                    onClick={() =>
                      setCollapsedNodes((m) => ({ ...m, [nodeGroup.nodeKey]: !m[nodeGroup.nodeKey] }))
                    }
                    className="text-muted-foreground hover:text-foreground flex min-w-0 flex-1 items-center gap-1.5 text-left text-[11px] font-semibold tracking-wide cursor-pointer"
                  >
                    <ChevronRight
                      className={cn(
                        'size-3 shrink-0 opacity-70 transition-transform duration-150',
                        !isNodeCollapsed && 'rotate-90',
                      )}
                    />
                    <span
                      className={cn('size-1.5 shrink-0 rounded-full', dotClass)}
                      title={statusTitle}
                      aria-hidden
                    />
                    <Server className="size-3 shrink-0 opacity-75" />
                    <span className="truncate">{nodeGroup.label}</span>
                    {nodeGroup.sessions.length > 0 && (
                      <span className="text-muted-foreground/60 font-mono text-[10px] font-normal tabular-nums">
                        {nodeGroup.sessions.length}
                      </span>
                    )}
                  </button>

                  <button
                    type="button"
                    disabled={isCreating}
                    onClick={() => void handleNewSession(nodeGroup.nodeKey, nodeGroup.targetHost)}
                    title={`${t('sidebar.newSession')} (${nodeGroup.label})`}
                    aria-label={`${t('sidebar.newSession')} (${nodeGroup.label})`}
                    className="text-muted-foreground hover:bg-[var(--onyx-selected)] hover:text-foreground inline-flex h-5.5 shrink-0 items-center gap-0.5 rounded-md px-1.5 text-[10.5px] transition-colors disabled:opacity-50 cursor-pointer"
                  >
                    <Plus className="size-3" />
                    <span>{t('sidebar.newSessionShort')}</span>
                  </button>
                </>
              )}
            </div>

            {/* Level 2: Sessions (Projects) under this Host Node */}
            {!isSavedProfile && !isNodeCollapsed && (
              <div className="flex flex-col gap-1 pl-1.5">
                {nodeGroup.sessions.length === 0 ? (
                  <div className="border-border/50 flex items-center justify-between rounded-lg border border-dashed px-2.5 py-2 text-[11px] text-muted-foreground">
                    <span>{t('sidebar.emptySessions')}</span>
                    <button
                      type="button"
                      disabled={isCreating}
                      onClick={() => void handleNewSession(nodeGroup.nodeKey, nodeGroup.targetHost)}
                      className="text-foreground hover:bg-accent inline-flex h-6 items-center gap-1 rounded-md px-2 text-[11px] font-medium transition-colors cursor-pointer"
                    >
                      <Plus className="size-3" />
                      <span>{t('sidebar.newSession')}</span>
                    </button>
                  </div>
                ) : (
                  nodeGroup.sessions.map((sess) => {
                    const view = model.views[sess.session_id]
                    const isActiveSession = model.activeSessionId === sess.session_id
                    const isCollapsed = Boolean(collapsedSessions[sess.session_id]) && !q
                    const windows = view?.windows ?? []
                    const isEditingSession =
                      inlineEdit?.kind === 'session' && inlineEdit.sessionId === sess.session_id

                    return (
                      <div
                        key={sess.session_id}
                        data-session-group={sess.session_id}
                        className="flex flex-col gap-0.5"
                      >
                        {/* Session (Project) Row */}
                        <div
                          onContextMenu={(e) =>
                            openContextAt(e, {
                              kind: 'session',
                              sessionId: sess.session_id,
                              label: sess.label || 'default',
                              host: nodeGroup.targetHost,
                            })
                          }
                          className={cn(
                            'group/sess relative flex w-full items-center gap-1 rounded-[7px] px-1.5 transition-colors hover:bg-[var(--onyx-selected)]/55',
                            mobileHome ? 'h-9' : 'h-7',
                          )}
                        >
                          {isEditingSession ? (
                            <div className="flex min-w-0 flex-1 items-center gap-1.5">
                              <ChevronRight
                                className={cn(
                                  'text-muted-foreground/70 size-3 shrink-0',
                                  !isCollapsed && 'rotate-90',
                                )}
                              />
                              <input
                                ref={editInputRef}
                                value={inlineEdit.value}
                                onChange={(e) => setInlineEdit({ ...inlineEdit, value: e.target.value })}
                                onBlur={() => void commitInlineEdit()}
                                onKeyDown={(e) => {
                                  if (e.key === 'Enter') {
                                    e.preventDefault()
                                    void commitInlineEdit()
                                  } else if (e.key === 'Escape') {
                                    e.preventDefault()
                                    setInlineEdit(null)
                                  }
                                }}
                                aria-label={t('sidebar.renameSession')}
                                className="border-ring bg-background text-foreground h-5.5 min-w-0 flex-1 rounded border px-1.5 text-[12px] font-medium outline-none"
                              />
                            </div>
                          ) : (
                            <button
                              type="button"
                              onClick={() =>
                                setCollapsedSessions((m) => ({
                                  ...m,
                                  [sess.session_id]: !m[sess.session_id],
                                }))
                              }
                              onDoubleClick={(e) => {
                                e.stopPropagation()
                                setInlineEdit({
                                  kind: 'session',
                                  sessionId: sess.session_id,
                                  value: sess.label || 'default',
                                })
                              }}
                              title={t('sidebar.sessionRowHint')}
                              className={cn(
                                'flex min-w-0 flex-1 items-center gap-1.5 text-left font-medium cursor-pointer',
                                isActiveSession ? 'text-foreground' : 'text-foreground/80 hover:text-foreground',
                                mobileHome ? 'text-[13.5px]' : 'text-[12px]',
                              )}
                            >
                              <ChevronRight
                                className={cn(
                                  'text-muted-foreground/70 size-3 shrink-0 transition-transform duration-150',
                                  !isCollapsed && 'rotate-90',
                                )}
                              />
                              <span className="min-w-0 truncate">{sess.label || 'default'}</span>
                            </button>
                          )}

                          {!isEditingSession && (
                            <>
                              <span className="text-muted-foreground/55 pointer-events-none shrink-0 pr-1 font-mono text-[10.5px] tabular-nums transition-opacity duration-100 group-hover/sess:opacity-0 group-focus-within/sess:opacity-0 touch:opacity-0">
                                {windows.length}
                              </span>

                              <div className="absolute top-1/2 right-1 flex -translate-y-1/2 items-center gap-0.5 rounded-md bg-[var(--worktree-sidebar)]/95 pl-1 opacity-0 transition-opacity duration-100 group-hover/sess:opacity-100 group-focus-within/sess:opacity-100 touch:opacity-100">
                                <button
                                  type="button"
                                  title={`${t('sidebar.newTab')} (⌘T)`}
                                  aria-label={`${t('sidebar.newTab')} (${sess.label || 'default'})`}
                                  onClick={async (e) => {
                                    e.stopPropagation()
                                    const ok = await appStore.createWindow({
                                      sessionId: sess.session_id,
                                      host: nodeGroup.targetHost,
                                    })
                                    if (ok) onAfterSelect?.()
                                    else toast.error(t('sidebar.createTabFailed'))
                                  }}
                                  className="text-muted-foreground hover:bg-foreground/10 hover:text-foreground flex size-5.5 items-center justify-center rounded-md transition-colors cursor-pointer"
                                >
                                  <Plus className="size-3.5" />
                                </button>
                                {model.sessions.length > 1 && (
                                  <button
                                    type="button"
                                    title={t('sidebar.closeSessionUndo')}
                                    aria-label={`${t('sidebar.closeSession')} ${sess.label || 'default'}`}
                                    onClick={(e) => {
                                      e.stopPropagation()
                                      void appStore.destroySession(sess.session_id, true)
                                    }}
                                    className="text-muted-foreground hover:bg-[var(--bad-bg)] hover:text-[var(--bad)] flex size-5.5 items-center justify-center rounded-md transition-colors cursor-pointer"
                                  >
                                    <Trash2 className="size-3" />
                                  </button>
                                )}
                              </div>
                            </>
                          )}
                        </div>

                        {/* Level 3: Tabs (Windows) under this Session, with stacked multi-panel icons */}
                        {!isCollapsed && (
                          <div className="flex flex-col gap-0.5">
                            {windows.map((win, idx) => {
                              const isActiveWin =
                                isActiveSession && view?.active_window_id === win.window_id
                              const stats = windowStatusSummary(win, model.blockMeta)
                              const panels = describeWindowPanels(win, model.blockMeta, providerByBlockId)
                              const dotSt = mapDotState(stats.topState)
                              const showDot = isSignalState(dotSt)
                              const focusedMeta = win.focused_block_id
                                ? model.blockMeta[win.focused_block_id]
                                : undefined
                              const focusedPanel =
                                panels.find((p) => p.focused) ?? panels[0]
                              const label =
                                win.label?.trim() ||
                                focusedPanel?.label?.trim() ||
                                t('sidebar.tabFallback', { index: idx + 1 })
                              const subtitle =
                                focusedMeta?.primaryStatus?.msg ||
                                focusedMeta?.primaryStatus?.title ||
                                focusedMeta?.pwd ||
                                ''
                              const isEditingWin =
                                inlineEdit?.kind === 'window' &&
                                inlineEdit.sessionId === sess.session_id &&
                                inlineEdit.windowId === win.window_id

                              return (
                                <div
                                  key={win.window_id}
                                  data-window-row={win.window_id}
                                  data-active-window={isActiveWin ? 'true' : undefined}
                                  draggable={!mobileHome && !isEditingWin && windows.length > 1}
                                  onDragStart={(e) => {
                                    e.dataTransfer.setData(
                                      DRAG_WIN_MIME,
                                      JSON.stringify({
                                        sessionId: sess.session_id,
                                        windowId: win.window_id,
                                      }),
                                    )
                                    e.dataTransfer.effectAllowed = 'move'
                                  }}
                                  onDragOver={(e) => {
                                    if (!e.dataTransfer.types.includes(DRAG_WIN_MIME)) return
                                    e.preventDefault()
                                    e.dataTransfer.dropEffect = 'move'
                                    if (dropTargetWinId !== win.window_id) setDropTargetWinId(win.window_id)
                                  }}
                                  onDragLeave={() => {
                                    if (dropTargetWinId === win.window_id) setDropTargetWinId(null)
                                  }}
                                  onDrop={(e) => {
                                    setDropTargetWinId(null)
                                    const raw = e.dataTransfer.getData(DRAG_WIN_MIME)
                                    if (!raw) return
                                    try {
                                      const parsed = JSON.parse(raw) as {
                                        sessionId?: string
                                        windowId?: string
                                      }
                                      if (
                                        parsed.sessionId === sess.session_id &&
                                        parsed.windowId &&
                                        parsed.windowId !== win.window_id
                                      ) {
                                        e.preventDefault()
                                        void appStore.moveWindow(
                                          sess.session_id,
                                          parsed.windowId,
                                          win.window_id,
                                        )
                                      }
                                    } catch {
                                      /* ignore */
                                    }
                                  }}
                                  onContextMenu={(e) =>
                                    openContextAt(e, {
                                      kind: 'window',
                                      sessionId: sess.session_id,
                                      windowId: win.window_id,
                                      label,
                                      index: idx,
                                      total: windows.length,
                                      cwd: focusedMeta?.pwd,
                                      focusedBlockId: win.focused_block_id ?? panels[0]?.blockId,
                                    })
                                  }
                                  className={cn(
                                    'group relative flex items-center rounded-[8px] transition-colors',
                                    isActiveWin
                                      ? 'bg-[var(--onyx-selected)] text-foreground font-medium'
                                      : 'text-foreground/78 hover:bg-[var(--onyx-selected)]/65 hover:text-foreground',
                                    dropTargetWinId === win.window_id && 'ring-1 ring-[var(--claude)]',
                                  )}
                                >
                                  {isEditingWin ? (
                                    <div className="flex min-h-[34px] min-w-0 flex-1 items-center gap-2 py-1 pr-2 pl-4">
                                      <StackedPanelIcons panels={panels} />
                                      <input
                                        ref={editInputRef}
                                        value={inlineEdit.value}
                                        onChange={(e) =>
                                          setInlineEdit({ ...inlineEdit, value: e.target.value })
                                        }
                                        onBlur={() => void commitInlineEdit()}
                                        onKeyDown={(e) => {
                                          if (e.key === 'Enter') {
                                            e.preventDefault()
                                            void commitInlineEdit()
                                          } else if (e.key === 'Escape') {
                                            e.preventDefault()
                                            setInlineEdit(null)
                                          }
                                        }}
                                        aria-label={t('sidebar.renameTab')}
                                        className="border-ring bg-background text-foreground h-6 min-w-0 flex-1 rounded border px-1.5 text-[12px] outline-none"
                                      />
                                    </div>
                                  ) : (
                                    <>
                                      <button
                                        type="button"
                                        onClick={() => {
                                          void appStore.focusWindow(sess.session_id, win.window_id)
                                          onAfterSelect?.()
                                        }}
                                        onDoubleClick={(e) => {
                                          e.stopPropagation()
                                          setInlineEdit({
                                            kind: 'window',
                                            sessionId: sess.session_id,
                                            windowId: win.window_id,
                                            value: label,
                                          })
                                        }}
                                        className={cn(
                                          'flex min-w-0 flex-1 cursor-pointer items-center gap-2 rounded-[8px] pr-2 text-left',
                                          mobileHome
                                            ? 'min-h-[42px] py-2 pl-5 text-[14px]'
                                            : 'min-h-[34px] py-1.5 pl-4 text-[12.5px]',
                                        )}
                                      >
                                        <span className="relative flex shrink-0 items-center">
                                          <StackedPanelIcons
                                            panels={panels}
                                            hoveredBlockId={snap.hoveredBlockId}
                                            onHoverBlock={(bid) => appStore.setHoveredBlockId(bid)}
                                            onSelectBlock={(bid) => {
                                              void appStore.focusBlock(sess.session_id, bid)
                                              onAfterSelect?.()
                                            }}
                                          />
                                          {showDot && (
                                            <span className="bg-[var(--worktree-sidebar)] absolute -top-0.5 -right-0.5 z-40 rounded-full p-[1px]">
                                              <StatusDot state={dotSt} className="size-1.5" />
                                            </span>
                                          )}
                                        </span>

                                        <span className="flex min-w-0 flex-1 flex-col">
                                          <span className="flex items-center gap-1.5">
                                            <span className="min-w-0 truncate leading-4">{label}</span>
                                            {stats.unread && !isActiveWin && (
                                              <span
                                                className="size-1.5 shrink-0 rounded-full bg-[var(--st-done)]"
                                                title={t('sidebar.unread')}
                                                aria-label={t('sidebar.unread')}
                                              />
                                            )}
                                          </span>
                                          {subtitle && (
                                            <span className="text-muted-foreground/70 truncate font-mono text-[10px] leading-3.5 font-normal">
                                              {subtitle}
                                            </span>
                                          )}
                                        </span>

                                        <span className="text-muted-foreground/65 flex shrink-0 items-center gap-1 font-mono text-[10px] transition-opacity group-hover:opacity-0">
                                          {stats.floatingCount > 0 && (
                                            <span
                                              className="inline-flex items-center gap-0.5 text-[var(--info)]"
                                              title={t('sidebar.floatingCount', { count: stats.floatingCount })}
                                            >
                                              <Layers className="size-2.5" />
                                              {stats.floatingCount}
                                            </span>
                                          )}
                                        </span>
                                      </button>

                                      <button
                                        type="button"
                                        title={t('sidebar.closeTabUndo')}
                                        aria-label={`${t('sidebar.closeTab')} ${label}`}
                                        onClick={(e) => {
                                          e.stopPropagation()
                                          void appStore.closeWindow(sess.session_id, win.window_id, true)
                                        }}
                                        className="text-muted-foreground hover:bg-[var(--bad-bg)] hover:text-[var(--bad)] absolute right-1.5 flex size-5.5 items-center justify-center rounded-md opacity-0 transition-opacity group-hover:opacity-100 group-focus-within:opacity-100 touch:opacity-100 cursor-pointer"
                                      >
                                        <X className="size-3" />
                                      </button>
                                    </>
                                  )}
                                </div>
                              )
                            })}
                          </div>
                        )}
                      </div>
                    )
                  })
                )}
              </div>
            )}
          </section>
        )
      })}

      {/* Right-click Context Menu for Sessions & Tabs */}
      {contextMenu && (
        <div
          ref={menuRef}
          role="menu"
          style={{ left: contextMenu.x, top: contextMenu.y }}
          className="border-border bg-popover text-popover-foreground fixed z-[70] w-48 rounded-xl border p-1 shadow-2xl"
        >
          {contextMenu.kind === 'session' ? (
            <>
              <button
                type="button"
                role="menuitem"
                onClick={() => {
                  setInlineEdit({
                    kind: 'session',
                    sessionId: contextMenu.sessionId,
                    value: contextMenu.label,
                  })
                  setContextMenu(null)
                }}
                className="hover:bg-[var(--onyx-selected)] flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs transition-colors cursor-pointer"
              >
                <Pencil className="size-3.5 text-muted-foreground" />
                <span>{t('sidebar.renameSession')}</span>
              </button>
              <button
                type="button"
                role="menuitem"
                onClick={async () => {
                  const sid = contextMenu.sessionId
                  const host = contextMenu.host
                  setContextMenu(null)
                  const ok = await appStore.createWindow({ sessionId: sid, host })
                  if (ok) onAfterSelect?.()
                  else toast.error(t('sidebar.createTabFailed'))
                }}
                className="hover:bg-[var(--onyx-selected)] flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs transition-colors cursor-pointer"
              >
                <Terminal className="size-3.5 text-muted-foreground" />
                <span>{t('sidebar.newTerminalTab')}</span>
              </button>
              <button
                type="button"
                role="menuitem"
                onClick={() => {
                  const sid = contextMenu.sessionId
                  setContextMenu(null)
                  appStore.openFiles('', '~', { sessionId: sid })
                  onAfterSelect?.()
                }}
                className="hover:bg-[var(--onyx-selected)] flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs transition-colors cursor-pointer"
              >
                <FolderOpen className="size-3.5 text-[var(--claude)]" />
                <span>{t('sidebar.newFileTab')}</span>
              </button>
              <button
                type="button"
                role="menuitem"
                onClick={() => {
                  const sid = contextMenu.sessionId
                  setContextMenu(null)
                  appStore.openBrowser('', { sessionId: sid })
                  onAfterSelect?.()
                }}
                className="hover:bg-[var(--onyx-selected)] flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs transition-colors cursor-pointer"
              >
                <Globe className="size-3.5 text-[var(--info)]" />
                <span>{t('sidebar.newBrowserTab')}</span>
              </button>
              <button
                type="button"
                role="menuitem"
                onClick={async () => {
                  const lbl = `${contextMenu.label} copy`
                  const host = contextMenu.host
                  setContextMenu(null)
                  const ok = await appStore.createSession({ label: lbl, host })
                  if (ok) {
                    toast.success(t('sidebar.duplicatedSession', { name: lbl }))
                    onAfterSelect?.()
                  } else toast.error(t('sidebar.duplicateSessionFailed'))
                }}
                className="hover:bg-[var(--onyx-selected)] flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs transition-colors cursor-pointer"
              >
                <Copy className="size-3.5 text-muted-foreground" />
                <span>{t('sidebar.duplicateSession')}</span>
              </button>
              <div className="my-1 h-px bg-border/60" />
              <button
                type="button"
                role="menuitem"
                onClick={() => {
                  const sid = contextMenu.sessionId
                  setContextMenu(null)
                  void appStore.destroySession(sid, true)
                }}
                className="hover:bg-[var(--bad-bg)] hover:text-[var(--bad)] flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs text-muted-foreground transition-colors cursor-pointer"
              >
                <Trash2 className="size-3.5" />
                <span>{t('sidebar.closeSession')}</span>
              </button>
            </>
          ) : (
            <>
              <button
                type="button"
                role="menuitem"
                onClick={() => {
                  setInlineEdit({
                    kind: 'window',
                    sessionId: contextMenu.sessionId,
                    windowId: contextMenu.windowId,
                    value: contextMenu.label,
                  })
                  setContextMenu(null)
                }}
                className="hover:bg-[var(--onyx-selected)] flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs transition-colors cursor-pointer"
              >
                <Pencil className="size-3.5 text-muted-foreground" />
                <span>{t('sidebar.renameTab')}</span>
              </button>
              <button
                type="button"
                role="menuitem"
                onClick={() => {
                  const { sessionId, windowId, cwd, focusedBlockId } = contextMenu
                  setContextMenu(null)
                  void appStore.focusWindow(sessionId, windowId)
                  appStore.openFiles('', cwd || '~', {
                    split: 'right',
                    sessionId,
                    anchorBlockId: focusedBlockId,
                  })
                  onAfterSelect?.()
                }}
                className="hover:bg-[var(--onyx-selected)] flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs transition-colors cursor-pointer"
              >
                <FolderOpen className="size-3.5 text-[var(--claude)]" />
                <span>{t('sidebar.splitWithFile')}</span>
              </button>
              <button
                type="button"
                role="menuitem"
                onClick={() => {
                  const { sessionId, windowId, focusedBlockId } = contextMenu
                  setContextMenu(null)
                  void appStore.focusWindow(sessionId, windowId)
                  appStore.openBrowser('', {
                    split: 'right',
                    sessionId,
                    anchorBlockId: focusedBlockId,
                  })
                  onAfterSelect?.()
                }}
                className="hover:bg-[var(--onyx-selected)] flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs transition-colors cursor-pointer"
              >
                <Globe className="size-3.5 text-[var(--info)]" />
                <span>{t('sidebar.splitWithBrowser')}</span>
              </button>
              <button
                type="button"
                role="menuitem"
                onClick={async () => {
                  const { sessionId, label, cwd } = contextMenu
                  setContextMenu(null)
                  const ok = await appStore.createWindow({
                    sessionId,
                    label: `${label} copy`,
                    cwd,
                  })
                  if (ok) onAfterSelect?.()
                  else toast.error(t('sidebar.duplicateTabFailed'))
                }}
                className="hover:bg-[var(--onyx-selected)] flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs transition-colors cursor-pointer"
              >
                <Copy className="size-3.5 text-muted-foreground" />
                <span>{t('sidebar.duplicateTab')}</span>
              </button>
              {contextMenu.index > 0 && (
                <button
                  type="button"
                  role="menuitem"
                  onClick={() => {
                    const { sessionId, windowId, index } = contextMenu
                    const prevWin = model.views[sessionId]?.windows[index - 1]
                    setContextMenu(null)
                    if (prevWin) void appStore.moveWindow(sessionId, windowId, prevWin.window_id)
                  }}
                  className="hover:bg-[var(--onyx-selected)] flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs transition-colors cursor-pointer"
                >
                  <ArrowUp className="size-3.5 text-muted-foreground" />
                  <span>{t('sidebar.moveTabUp')}</span>
                </button>
              )}
              {contextMenu.index < contextMenu.total - 1 && (
                <button
                  type="button"
                  role="menuitem"
                  onClick={() => {
                    const { sessionId, windowId, index } = contextMenu
                    const afterNextWin = model.views[sessionId]?.windows[index + 2]
                    setContextMenu(null)
                    void appStore.moveWindow(sessionId, windowId, afterNextWin?.window_id)
                  }}
                  className="hover:bg-[var(--onyx-selected)] flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs transition-colors cursor-pointer"
                >
                  <ArrowDown className="size-3.5 text-muted-foreground" />
                  <span>{t('sidebar.moveTabDown')}</span>
                </button>
              )}
              <div className="my-1 h-px bg-border/60" />
              <button
                type="button"
                role="menuitem"
                onClick={() => {
                  const { sessionId, windowId } = contextMenu
                  setContextMenu(null)
                  void appStore.closeWindow(sessionId, windowId, true)
                }}
                className="hover:bg-[var(--bad-bg)] hover:text-[var(--bad)] flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs text-muted-foreground transition-colors cursor-pointer"
              >
                <Trash2 className="size-3.5" />
                <span>{t('sidebar.closeTab')}</span>
              </button>
            </>
          )}
        </div>
      )}
    </div>
  )
}
