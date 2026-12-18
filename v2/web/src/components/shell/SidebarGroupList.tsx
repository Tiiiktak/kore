import {
  ChevronRight,
  Folder,
  FolderOpen,
  Pin,
  Plus,
  Server,
} from 'lucide-react'
import { toast } from 'sonner'
import { appStore } from '@/core/store'
import type { ActivityRecord, SessionBlock } from '@/core/types'
import { cn } from '@/core/utils'
import { SidebarSessionRow } from '@/components/shell/SidebarSessionRow'
import type { SidebarGroup } from '@/components/shell/helpers'

export function SidebarGroupList({
  groups,
  groupBy,
  searchQuery,
  multiHost,
  mobile,
  mobileHome,
  collapsed,
  activeTermKey,
  activityMap,
  seenSeqs,
  confirmKill,
  killingKey,
  onToggleCollapse,
  onOpenNew,
  onOpenOverview,
  onOpenSession,
  onAfterSelect,
  onOpenShare,
  onAskKill,
  onConfirmKill,
  onCancelKill,
}: {
  groups: SidebarGroup[]
  groupBy: 'project' | 'node'
  searchQuery: string
  multiHost: boolean
  mobile: boolean
  mobileHome: boolean
  collapsed: Record<string, boolean>
  activeTermKey: string | null
  activityMap: Map<string, ActivityRecord>
  seenSeqs: Record<string, number>
  confirmKill: string | null
  killingKey: string | null
  onToggleCollapse: (key: string) => void
  onOpenNew: () => void
  onOpenOverview?: () => void
  onOpenSession: (s: SessionBlock, split?: 'right' | 'down') => void
  onAfterSelect?: () => void
  onOpenShare: (s: SessionBlock) => void
  onAskKill: (key: string) => void
  onConfirmKill: (s: SessionBlock) => void
  onCancelKill: () => void
}) {
  if (groups.length === 0) {
    return (
      <div className="flex flex-col items-center gap-2 px-3 py-8 text-center">
        <div className="text-muted-foreground text-xs">
          {searchQuery ? '没有匹配的项目或工作区' : '暂无活跃工作区'}
        </div>
        <div className="flex items-center gap-1.5">
          <button
            type="button"
            onClick={onOpenNew}
            className="bg-primary text-primary-foreground hover:bg-primary/90 inline-flex h-7 items-center gap-1 rounded-lg px-2.5 text-xs font-medium shadow-xs transition-colors"
          >
            <Plus className="size-3.5" />
            <span>新建终端</span>
          </button>
          <button
            type="button"
            onClick={() => {
              if (onOpenOverview) onOpenOverview()
              else appStore.setMainView('overview')
            }}
            className="border-border bg-card hover:bg-accent text-foreground inline-flex h-7 items-center rounded-lg border px-2.5 text-xs font-medium transition-colors"
          >
            去总览
          </button>
        </div>
      </div>
    )
  }

  const isProject = groupBy === 'project'

  return (
    <div className="flex flex-col gap-3">
      {groups.map((g) => {
        const isCollapsed = Boolean(collapsed[g.key]) && !searchQuery.trim()
        return (
          <div key={g.key} className="flex flex-col gap-0.5">
            {isProject ? (
              <div
                className={cn(
                  'group/proj relative flex w-full items-center gap-1 rounded-[7px] px-1.5 transition-colors hover:bg-[var(--onyx-selected)]/55',
                  mobileHome ? 'h-9' : 'h-7',
                )}
              >
                <button
                  type="button"
                  onClick={() => onToggleCollapse(g.key)}
                  title={`${g.label} · ${appStore.nodeLabel(g.nodeIp)} · ${g.cwd}`}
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
                  {g.pinned ? (
                    <Pin className="text-[var(--claude)] size-3 shrink-0" />
                  ) : (
                    <Folder className="text-muted-foreground/75 size-3.5 shrink-0" />
                  )}
                  <span className="min-w-0 truncate">{g.label}</span>
                  {multiHost && g.sublabel && (
                    <span className="text-muted-foreground/65 inline-flex shrink-0 items-center gap-1 rounded bg-foreground/[0.04] px-1 py-0.5 text-[10px] font-normal">
                      {g.nodeColor && (
                        <span className="size-1.5 rounded-full" style={{ background: g.nodeColor }} aria-hidden />
                      )}
                      <span className="max-w-[54px] truncate">{g.sublabel}</span>
                    </span>
                  )}
                </button>

                <span className="text-muted-foreground/55 pointer-events-none shrink-0 pr-1 font-mono text-[10.5px] tabular-nums transition-opacity duration-100 group-hover/proj:opacity-0 group-focus-within/proj:opacity-0 touch:opacity-0">
                  {g.sessions.length}
                </span>

                <div className="absolute top-1/2 right-1 flex -translate-y-1/2 items-center gap-0.5 rounded-md bg-[var(--worktree-sidebar)]/95 pl-1 opacity-0 transition-opacity duration-100 group-hover/proj:opacity-100 group-focus-within/proj:opacity-100 touch:opacity-100">
                  <button
                    type="button"
                    title="一键新建终端"
                    aria-label={`在 ${g.label} 新建终端`}
                    onClick={async (e) => {
                      e.stopPropagation()
                      const ok = await appStore.launchTerminal({ node_ip: g.nodeIp, cwd: g.cwd })
                      if (ok) onAfterSelect?.()
                      else toast.error('创建终端失败')
                    }}
                    className="text-muted-foreground hover:bg-foreground/10 hover:text-foreground flex size-5.5 items-center justify-center rounded-md transition-colors"
                  >
                    <Plus className="size-3.5" />
                  </button>
                  <button
                    type="button"
                    title="浏览项目文件"
                    aria-label={`浏览 ${g.label} 文件`}
                    onClick={(e) => {
                      e.stopPropagation()
                      appStore.openFiles(g.nodeIp, g.cwd)
                      onAfterSelect?.()
                    }}
                    className="text-muted-foreground hover:bg-foreground/10 hover:text-foreground flex size-5.5 items-center justify-center rounded-md transition-colors"
                  >
                    <FolderOpen className="size-3.5" />
                  </button>
                  <button
                    type="button"
                    title={g.pinned ? '取消置顶项目' : '置顶项目'}
                    aria-label={g.pinned ? '取消置顶项目' : '置顶项目'}
                    onClick={(e) => {
                      e.stopPropagation()
                      appStore.togglePinProject(g.nodeIp, g.cwd)
                    }}
                    className={cn(
                      'hover:bg-foreground/10 flex size-5.5 items-center justify-center rounded-md transition-colors',
                      g.pinned ? 'text-[var(--claude)]' : 'text-muted-foreground hover:text-foreground',
                    )}
                  >
                    <Pin className="size-3" />
                  </button>
                </div>
              </div>
            ) : (
              <div
                className={cn(
                  'flex h-6.5 w-full items-center gap-1 rounded-md px-2 text-[11.5px] font-medium tracking-wide transition-colors',
                  g.offline ? 'text-muted-foreground/60' : 'text-muted-foreground/80 hover:text-foreground',
                )}
              >
                <button
                  type="button"
                  onClick={() => onToggleCollapse(g.key)}
                  className="flex min-w-0 flex-1 items-center gap-1.5 text-left"
                >
                  <ChevronRight
                    className={cn(
                      'size-3 shrink-0 opacity-70 transition-transform duration-150',
                      !isCollapsed && 'rotate-90',
                    )}
                  />
                  <Server className="size-3.5 shrink-0 opacity-70" />
                  {multiHost && (
                    <span
                      className="size-1.5 shrink-0 rounded-full"
                      style={{ background: g.offline ? 'var(--bad)' : g.nodeColor }}
                      aria-hidden
                    />
                  )}
                  <span className="min-w-0 truncate">{g.label}</span>
                </button>
                <span className="ml-auto flex shrink-0 items-center gap-1.5">
                  {g.offline && (
                    <span className="rounded-full bg-[var(--bad-bg)] px-1.5 py-0.2 text-[10px] text-[var(--bad)]">
                      离线
                    </span>
                  )}
                  <span className="text-muted-foreground/55 font-mono text-[11px] tabular-nums">
                    {g.sessions.length}
                  </span>
                </span>
              </div>
            )}

            {!isCollapsed && (
              <div className="flex flex-col gap-0.5">
                {g.sessions.length === 0 ? (
                  <div className="text-muted-foreground/50 flex items-center justify-between py-1 pr-2 pl-6 text-[11.5px]">
                    <span>暂无工作区</span>
                    <button
                      type="button"
                      onClick={async () => {
                        const ok = await appStore.launchTerminal({ node_ip: g.nodeIp, cwd: g.cwd })
                        if (ok) onAfterSelect?.()
                        else toast.error('创建终端失败')
                      }}
                      className="hover:text-foreground text-[11px] transition-colors"
                    >
                      + 终端
                    </button>
                  </div>
                ) : (
                  g.sessions.map((s) => {
                    const sKey = `${s.node_ip}/${s.name}`
                    const isActive = activeTermKey === sKey
                    const act = activityMap.get(sKey)
                    const seenAt = seenSeqs[sKey] ?? 0
                    const isUnread =
                      !isActive &&
                      (s.state === 'waiting' ||
                        Boolean(
                          act &&
                            act.updated_at > seenAt &&
                            (act.state === 'blocked' || act.state === 'done' || act.state === 'error'),
                        ))
                    return (
                      <SidebarSessionRow
                        key={sKey}
                        session={s}
                        storeTitle={appStore.sessionTitle(s)}
                        activity={act}
                        isActive={isActive}
                        isUnread={isUnread}
                        mobile={mobile}
                        mobileHome={mobileHome}
                        indent={isProject}
                        showProjectMeta={!isProject}
                        showNodeMeta={false}
                        nodeLabel={appStore.nodeLabel(s.node_ip)}
                        nodeColor={g.nodeColor}
                        confirming={confirmKill === sKey}
                        killing={killingKey === sKey}
                        onOpen={() => onOpenSession(s)}
                        onSplitRight={() => onOpenSession(s, 'right')}
                        onShare={() => onOpenShare(s)}
                        onAskKill={() => onAskKill(sKey)}
                        onConfirmKill={() => onConfirmKill(s)}
                        onCancelKill={onCancelKill}
                      />
                    )
                  })
                )}
              </div>
            )}
          </div>
        )
      })}
    </div>
  )
}
