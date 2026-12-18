import { Columns2, Share2, Trash2 } from 'lucide-react'
import type { ActivityRecord, SessionBlock } from '@/core/types'
import { cn } from '@/core/utils'
import { ProgramIcon } from '@/components/icons/ProgramIcon'
import { StatusDot, isSignalState } from '@/components/icons/StatusDot'
import {
  basenameOf,
  effectiveSessionState,
  humanSessionTitle,
  sessionProvider,
  statusLabel,
} from '@/components/shell/helpers'

export function SidebarSessionRow({
  session,
  storeTitle,
  activity,
  isActive,
  isUnread,
  mobile,
  mobileHome = false,
  indent = true,
  showProjectMeta = false,
  showNodeMeta = false,
  nodeLabel,
  nodeColor,
  confirming,
  killing,
  onOpen,
  onSplitRight,
  onShare,
  onAskKill,
  onConfirmKill,
  onCancelKill,
}: {
  session: SessionBlock
  storeTitle: string
  activity?: ActivityRecord
  isActive: boolean
  isUnread: boolean
  mobile: boolean
  mobileHome?: boolean
  indent?: boolean
  showProjectMeta?: boolean
  showNodeMeta?: boolean
  nodeLabel?: string
  nodeColor?: string
  confirming: boolean
  killing: boolean
  onOpen: () => void
  onSplitRight: () => void
  onShare: () => void
  onAskKill: () => void
  onConfirmKill: () => void
  onCancelKill: () => void
}) {
  const title = humanSessionTitle(session, storeTitle)
  const prog = activity?.app || sessionProvider(session) || 'shell'
  const effState = effectiveSessionState(session, activity)
  const isDormant = effState === 'dormant'
  const showDot = isSignalState(effState)
  const liveCwd = session.live_cwd || session.cwd || '~'
  const projName = basenameOf(liveCwd)
  const liveStatus = statusLabel(effState, isDormant)
  const note = (activity?.msg || activity?.title || session.summary || '').trim()

  const subParts: string[] = []
  if (liveStatus && liveStatus !== '空闲') subParts.push(liveStatus)
  if (note) subParts.push(note)
  else if (showProjectMeta && projName && projName !== title) subParts.push(projName)
  if (showNodeMeta && nodeLabel) subParts.push(nodeLabel)
  if (subParts.length === 0 && liveStatus) subParts.push(liveStatus)

  const tooltip = [title, liveStatus, nodeLabel, liveCwd].filter(Boolean).join(' · ')

  return (
    <div
      data-workspace-row={`${session.node_ip}/${session.name}`}
      data-active-workspace={isActive ? 'true' : undefined}
      className={cn(
        'group relative flex items-start rounded-[8px] transition-colors',
        isActive
          ? 'bg-[var(--onyx-selected)] text-foreground font-medium'
          : 'text-foreground/78 hover:bg-[var(--onyx-selected)]/65 hover:text-foreground',
      )}
    >
      <button
        type="button"
        onClick={onOpen}
        title={tooltip}
        className={cn(
          'flex min-w-0 flex-1 cursor-pointer items-start gap-2 rounded-[8px] pr-2 text-left',
          mobileHome ? 'min-h-[46px] py-2 text-[14.5px]' : 'min-h-[38px] py-1.5 text-[13px]',
          indent ? (mobileHome ? 'pl-6' : 'pl-5') : 'pl-2.5',
        )}
      >
        <span
          className={cn(
            'relative mt-[2px] flex size-[18px] shrink-0 items-center justify-center',
            isDormant && 'opacity-75',
          )}
        >
          <ProgramIcon program={prog} size="xs" />
          {showDot && (
            <span className="bg-[var(--worktree-sidebar)] absolute -right-0.5 -bottom-0.5 flex items-center justify-center rounded-full p-[1px]">
              <StatusDot state={effState} className="size-1.5" />
            </span>
          )}
        </span>

        <div className="flex min-w-0 flex-1 flex-col gap-0.5">
          <div className="flex items-center gap-1.5">
            <span className="min-w-0 truncate leading-4.5">{title}</span>
            {isDormant && (
              <span className="text-st-dormant bg-st-dormant-bg shrink-0 rounded-full px-1.5 py-0.2 text-[9.5px] font-normal">
                休眠
              </span>
            )}
            {isUnread && (
              <span
                className="size-1.5 shrink-0 rounded-full bg-[var(--st-done)]"
                title="未读"
                aria-label="未读"
              />
            )}
            {showNodeMeta && nodeColor && (
              <span
                className="size-1.5 shrink-0 rounded-full opacity-75"
                style={{ background: nodeColor }}
                title={nodeLabel}
                aria-hidden
              />
            )}
          </div>

          {subParts.length > 0 && (
            <span className="text-muted-foreground/75 truncate text-[10.5px] leading-3.5 font-normal">
              {subParts.join(' · ')}
            </span>
          )}
        </div>
      </button>

      <div
        onClick={(e) => e.stopPropagation()}
        className={cn(
          'absolute top-1.5 right-1.5 flex items-center gap-0.5 rounded-md pl-1 transition-opacity duration-100',
          isActive ? 'bg-[var(--onyx-selected)]' : 'bg-[var(--worktree-sidebar)]/95',
          confirming
            ? 'opacity-100'
            : mobile
              ? 'opacity-80'
              : 'opacity-0 group-hover:opacity-100 group-focus-within:opacity-100 touch:opacity-100',
        )}
      >
        {confirming ? (
          <>
            <button
              type="button"
              disabled={killing}
              onClick={onConfirmKill}
              className="rounded-md bg-[var(--bad)] px-1.5 py-0.5 text-[10px] font-medium text-white hover:opacity-90"
            >
              {killing ? '…' : '确认'}
            </button>
            <button
              type="button"
              onClick={onCancelKill}
              className="bg-muted text-muted-foreground hover:text-foreground rounded-md px-1.5 py-0.5 text-[10px]"
            >
              取消
            </button>
          </>
        ) : (
          <>
            {!mobile && (
              <button
                type="button"
                onClick={onSplitRight}
                title="右侧分屏打开"
                aria-label="右侧分屏打开"
                className="text-muted-foreground hover:bg-foreground/10 hover:text-foreground flex size-6 items-center justify-center rounded-md transition-colors"
              >
                <Columns2 className="size-3.5" />
              </button>
            )}
            <button
              type="button"
              onClick={onShare}
              title="分享只读链接"
              aria-label="分享只读链接"
              className="text-muted-foreground hover:bg-foreground/10 hover:text-foreground flex size-6 items-center justify-center rounded-md transition-colors"
            >
              <Share2 className="size-3.5" />
            </button>
            <button
              type="button"
              onClick={onAskKill}
              title="关闭会话"
              aria-label="关闭会话"
              className="text-muted-foreground hover:bg-[var(--bad-bg)] hover:text-[var(--bad)] flex size-6 items-center justify-center rounded-md transition-colors"
            >
              <Trash2 className="size-3.5" />
            </button>
          </>
        )}
      </div>
    </div>
  )
}
