import { Columns2, Share2, Trash2 } from 'lucide-react'
import type { ActivityRecord, SessionBlock } from '@/core/types'
import { AgentIcon } from '@/components/icons/AgentIcon'
import {
  humanSessionTitle,
  sessionProvider,
  shortCwd,
  statusDotClass,
  statusLabel,
} from '@/components/shell/helpers'

export function SidebarSessionRow({
  session,
  storeTitle,
  activity,
  isActive,
  isUnread,
  mobile,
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
  const snippet = session.summary?.trim() || activity?.msg?.trim() || shortCwd(session.live_cwd || session.cwd)

  return (
    <div
      onClick={onOpen}
      role="button"
      tabIndex={0}
      onKeyDown={(e) => {
        if (e.key === 'Enter' || e.key === ' ') {
          e.preventDefault()
          onOpen()
        }
      }}
      className={`group/row relative flex cursor-pointer items-start gap-2 rounded-lg px-2 py-1.5 transition-colors ${
        isActive
          ? 'bg-[var(--bg-selected)] text-[var(--text)]'
          : 'text-[var(--text)]/90 hover:bg-[var(--bg-hover)]'
      }`}
    >
      <div className="relative mt-0.5 shrink-0">
        <AgentIcon provider={sessionProvider(session)} size={15} />
        <span
          title={statusLabel(session.state, session.dormant)}
          className={`absolute -right-0.5 -bottom-0.5 size-2 rounded-full ring-2 ring-[var(--bg-rail)] ${statusDotClass(session.state, session.dormant)}`}
        />
      </div>

      <div className="min-w-0 flex-1">
        <div className="flex items-center gap-1.5">
          <span className="truncate text-[12px] font-medium leading-tight">{title}</span>
          {isUnread && <span title="有未读动态" className="size-1.5 shrink-0 rounded-full bg-[var(--brand)]" />}
        </div>
        <div className="mt-0.5 truncate text-[10.5px] text-[var(--text-muted)]">{snippet}</div>
      </div>

      <div
        onClick={(e) => e.stopPropagation()}
        className={`flex shrink-0 items-center gap-0.5 self-center transition-opacity ${
          confirming
            ? 'opacity-100'
            : mobile
              ? 'opacity-85'
              : 'opacity-0 group-hover/row:opacity-100 group-focus-within/row:opacity-100'
        }`}
      >
        {confirming ? (
          <>
            <button
              type="button"
              disabled={killing}
              onClick={onConfirmKill}
              className="rounded bg-[var(--bad)] px-1.5 py-0.5 text-[10px] font-medium text-white hover:brightness-110"
            >
              {killing ? '…' : '确认'}
            </button>
            <button
              type="button"
              onClick={onCancelKill}
              className="rounded bg-[var(--bg-elevated)] px-1 py-0.5 text-[10px] text-[var(--text-muted)] hover:text-[var(--text)]"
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
                title="向右分屏打开"
                className="rounded p-1 text-[var(--text-muted)] hover:bg-[var(--bg-elevated)] hover:text-[var(--text)]"
              >
                <Columns2 className="size-3" />
              </button>
            )}
            <button
              type="button"
              onClick={onShare}
              title="分享只读链接"
              className="rounded p-1 text-[var(--text-muted)] hover:bg-[var(--bg-elevated)] hover:text-[var(--text)]"
            >
              <Share2 className="size-3" />
            </button>
            <button
              type="button"
              onClick={onAskKill}
              title="关闭会话"
              className="rounded p-1 text-[var(--text-muted)] hover:bg-[var(--bad)]/15 hover:text-[var(--bad)]"
            >
              <Trash2 className="size-3" />
            </button>
          </>
        )}
      </div>
    </div>
  )
}
