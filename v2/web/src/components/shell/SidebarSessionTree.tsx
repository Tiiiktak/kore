import { useState } from 'react'
import {
  ChevronRight,
  Columns2,
  Layers,
  Plus,
  Server,
  Trash2,
  X,
} from 'lucide-react'
import { toast } from 'sonner'
import {
  getFloatingLayers,
  getWindowBlockIds,
  type BlockRuntimeMeta,
  type ObjectModelState,
} from '@/core/objectModel'
import type { ProgramStatusStateKind, WindowView } from '@/core/protocol'
import { appStore } from '@/core/store'
import { cn } from '@/core/utils'
import { StatusDot, isSignalState } from '@/components/icons/StatusDot'

const STATE_RANK: Record<ProgramStatusStateKind, number> = {
  blocked: 4,
  error: 3,
  working: 2,
  done: 1,
  idle: 0,
}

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
  const [collapsedSessions, setCollapsedSessions] = useState<Record<string, boolean>>({})
  const [creating, setCreating] = useState(false)
  const q = searchQuery.trim().toLowerCase()

  const onlineHosts = model.hosts.filter((h) => h.online !== false)
  const sessions = model.sessions.filter((s) => {
    if (!q) return true
    if ((s.label || s.session_id).toLowerCase().includes(q)) return true
    const view = model.views[s.session_id]
    if (!view) return false
    return view.windows.some(
      (w) =>
        (w.label || '').toLowerCase().includes(q) ||
        w.layers.some((l) =>
          l.blocks.some((b) => {
            const meta = model.blockMeta[b.block_id]
            return `${b.label} ${meta?.title || ''} ${meta?.pwd || ''}`.toLowerCase().includes(q)
          }),
        ),
    )
  })

  const handleNewSession = async () => {
    if (creating) return
    setCreating(true)
    try {
      const ok = await appStore.createSession()
      if (ok) onAfterSelect?.()
      else toast.error('创建会话失败')
    } finally {
      setCreating(false)
    }
  }

  return (
    <div className="flex flex-col gap-2.5">
      {/* Host Header */}
      <div className="flex items-center justify-between px-1.5 pt-0.5">
        <div className="text-muted-foreground/80 flex min-w-0 items-center gap-1.5 text-[11px] font-medium tracking-wide">
          <Server className="size-3 shrink-0 opacity-75" />
          <span className="truncate">{hostLabel}</span>
          {onlineHosts.length > 0 && (
            <span className="bg-foreground/[0.05] text-muted-foreground rounded-full px-1.5 py-0.2 font-mono text-[10px]">
              +{onlineHosts.length}
            </span>
          )}
        </div>
        <button
          type="button"
          disabled={creating}
          onClick={() => void handleNewSession()}
          title="新建会话"
          aria-label="新建会话"
          className="text-muted-foreground hover:bg-[var(--onyx-selected)] hover:text-foreground inline-flex h-5.5 items-center gap-1 rounded-md px-1.5 text-[11px] transition-colors disabled:opacity-50"
        >
          <Plus className="size-3" />
          <span>会话</span>
        </button>
      </div>

      {sessions.length === 0 ? (
        <div className="flex flex-col items-center gap-2 px-3 py-8 text-center">
          <div className="text-muted-foreground text-xs">
            {q ? '没有匹配的会话或窗口' : '暂无 v2.1 会话'}
          </div>
          <button
            type="button"
            disabled={creating}
            onClick={() => void handleNewSession()}
            className="bg-primary text-primary-foreground hover:bg-primary/90 inline-flex h-7 items-center gap-1 rounded-lg px-2.5 text-xs font-medium shadow-xs transition-colors"
          >
            <Plus className="size-3.5" />
            <span>新建会话</span>
          </button>
        </div>
      ) : (
        sessions.map((sess) => {
          const view = model.views[sess.session_id]
          const isActiveSession = model.activeSessionId === sess.session_id
          const isCollapsed = Boolean(collapsedSessions[sess.session_id]) && !q
          const windows = view?.windows ?? []

          return (
            <div key={sess.session_id} className="flex flex-col gap-0.5">
              {/* Session Row */}
              <div
                className={cn(
                  'group/sess relative flex w-full items-center gap-1 rounded-[7px] px-1.5 transition-colors hover:bg-[var(--onyx-selected)]/55',
                  mobileHome ? 'h-9' : 'h-7',
                )}
              >
                <button
                  type="button"
                  onClick={() =>
                    setCollapsedSessions((m) => ({ ...m, [sess.session_id]: !m[sess.session_id] }))
                  }
                  className={cn(
                    'flex min-w-0 flex-1 items-center gap-1.5 text-left font-medium',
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

                <span className="text-muted-foreground/55 pointer-events-none shrink-0 pr-1 font-mono text-[10.5px] tabular-nums transition-opacity duration-100 group-hover/sess:opacity-0 group-focus-within/sess:opacity-0 touch:opacity-0">
                  {windows.length}
                </span>

                <div className="absolute top-1/2 right-1 flex -translate-y-1/2 items-center gap-0.5 rounded-md bg-[var(--worktree-sidebar)]/95 pl-1 opacity-0 transition-opacity duration-100 group-hover/sess:opacity-100 group-focus-within/sess:opacity-100 touch:opacity-100">
                  <button
                    type="button"
                    title="新建窗口 (⌘T)"
                    aria-label={`在 ${sess.label || 'default'} 新建窗口`}
                    onClick={async (e) => {
                      e.stopPropagation()
                      const ok = await appStore.createWindow({ sessionId: sess.session_id })
                      if (ok) onAfterSelect?.()
                      else toast.error('创建窗口失败')
                    }}
                    className="text-muted-foreground hover:bg-foreground/10 hover:text-foreground flex size-5.5 items-center justify-center rounded-md transition-colors"
                  >
                    <Plus className="size-3.5" />
                  </button>
                  {model.sessions.length > 1 && (
                    <button
                      type="button"
                      title="关闭会话（可撤销）"
                      aria-label={`关闭会话 ${sess.label || 'default'}`}
                      onClick={(e) => {
                        e.stopPropagation()
                        void appStore.destroySession(sess.session_id, true)
                      }}
                      className="text-muted-foreground hover:bg-[var(--bad-bg)] hover:text-[var(--bad)] flex size-5.5 items-center justify-center rounded-md transition-colors"
                    >
                      <Trash2 className="size-3" />
                    </button>
                  )}
                </div>
              </div>

              {/* Windows (Tabs) under this Session */}
              {!isCollapsed && (
                <div className="flex flex-col gap-0.5">
                  {windows.map((win, idx) => {
                    const isActiveWin = isActiveSession && view?.active_window_id === win.window_id
                    const stats = windowStatusSummary(win, model.blockMeta)
                    const dotSt = mapDotState(stats.topState)
                    const showDot = isSignalState(dotSt)
                    const focusedMeta = win.focused_block_id ? model.blockMeta[win.focused_block_id] : undefined
                    const primaryBlock =
                      win.layers.flatMap((l) => l.blocks).find((b) => b.block_id === win.focused_block_id) ??
                      win.layers[0]?.blocks[0]
                    const label =
                      win.label?.trim() ||
                      focusedMeta?.title?.trim() ||
                      primaryBlock?.label?.trim() ||
                      `窗口 ${idx + 1}`
                    const subtitle =
                      focusedMeta?.primaryStatus?.msg ||
                      focusedMeta?.primaryStatus?.title ||
                      focusedMeta?.pwd ||
                      ''

                    return (
                      <div
                        key={win.window_id}
                        data-window-row={win.window_id}
                        data-active-window={isActiveWin ? 'true' : undefined}
                        className={cn(
                          'group relative flex items-center rounded-[8px] transition-colors',
                          isActiveWin
                            ? 'bg-[var(--onyx-selected)] text-foreground font-medium'
                            : 'text-foreground/78 hover:bg-[var(--onyx-selected)]/65 hover:text-foreground',
                        )}
                      >
                        <button
                          type="button"
                          onClick={() => {
                            void appStore.focusWindow(sess.session_id, win.window_id)
                            onAfterSelect?.()
                          }}
                          className={cn(
                            'flex min-w-0 flex-1 cursor-pointer items-center gap-2 rounded-[8px] pr-2 text-left',
                            mobileHome ? 'min-h-[42px] py-2 pl-6 text-[14px]' : 'min-h-[34px] py-1.5 pl-5 text-[12.5px]',
                          )}
                        >
                          <span className="flex size-3.5 shrink-0 items-center justify-center">
                            {showDot ? (
                              <StatusDot state={dotSt} className="size-2" />
                            ) : (
                              <span className="bg-muted-foreground/45 size-1.5 rounded-full" />
                            )}
                          </span>

                          <span className="flex min-w-0 flex-1 flex-col">
                            <span className="flex items-center gap-1.5">
                              <span className="min-w-0 truncate leading-4">{label}</span>
                              {stats.unread && !isActiveWin && (
                                <span
                                  className="size-1.5 shrink-0 rounded-full bg-[var(--st-done)]"
                                  title="未读"
                                  aria-label="未读"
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
                            {stats.blockCount > 1 && (
                              <span className="inline-flex items-center gap-0.5" title={`${stats.blockCount} 个分屏`}>
                                <Columns2 className="size-2.5" />
                                {stats.blockCount}
                              </span>
                            )}
                            {stats.floatingCount > 0 && (
                              <span className="inline-flex items-center gap-0.5 text-[var(--info)]" title={`${stats.floatingCount} 个浮动窗`}>
                                <Layers className="size-2.5" />
                                {stats.floatingCount}
                              </span>
                            )}
                          </span>
                        </button>

                        <button
                          type="button"
                          title="关闭窗口（可撤销）"
                          aria-label={`关闭窗口 ${label}`}
                          onClick={(e) => {
                            e.stopPropagation()
                            void appStore.closeWindow(sess.session_id, win.window_id, true)
                          }}
                          className="text-muted-foreground hover:bg-[var(--bad-bg)] hover:text-[var(--bad)] absolute right-1.5 flex size-5.5 items-center justify-center rounded-md opacity-0 transition-opacity group-hover:opacity-100 group-focus-within:opacity-100 touch:opacity-100"
                        >
                          <X className="size-3" />
                        </button>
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
  )
}
