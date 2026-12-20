import { useMemo } from 'react'
import { Activity, Bell } from 'lucide-react'
import {
  groupBlocksByActivity,
  type ActivityGroupItem,
  type ObjectModelState,
} from '@/core/objectModel'
import type { I18nKey } from '@/core/i18n'
import type { ProgramStatusStateKind } from '@/core/protocol'
import { appStore } from '@/core/store'
import { useI18n } from '@/core/useI18n'
import { cn } from '@/core/utils'
import { ProgramIcon } from '@/components/icons/ProgramIcon'
import { ProgressPie } from '@/components/icons/ProgressPie'
import { StatusDot } from '@/components/icons/StatusDot'

const GROUP_META: Array<{
  state: ProgramStatusStateKind
  labelKey: I18nKey
  dotState: string
  pillClass: string
}> = [
  {
    state: 'blocked',
    labelKey: 'activity.blocked',
    dotState: 'waiting',
    pillClass: 'bg-[var(--st-waiting-bg)] text-[var(--st-waiting)]',
  },
  {
    state: 'error',
    labelKey: 'activity.error',
    dotState: 'error',
    pillClass: 'bg-[var(--st-dead-bg)] text-[var(--st-dead)]',
  },
  {
    state: 'done',
    labelKey: 'activity.done',
    dotState: 'done',
    pillClass: 'bg-[var(--st-done-bg)] text-[var(--st-done)]',
  },
  {
    state: 'working',
    labelKey: 'activity.working',
    dotState: 'busy',
    pillClass: 'bg-[var(--st-busy-bg)] text-[var(--st-busy)]',
  },
  {
    state: 'idle',
    labelKey: 'activity.idle',
    dotState: 'idle',
    pillClass: 'bg-foreground/[0.06] text-muted-foreground',
  },
]

export function SidebarActivityList({
  model,
  searchQuery,
  onAfterSelect,
}: {
  model: ObjectModelState
  searchQuery: string
  onAfterSelect?: () => void
}) {
  const { t } = useI18n()
  const grouped = useMemo(() => groupBlocksByActivity(model), [model])
  const q = searchQuery.trim().toLowerCase()

  const activeSession = model.activeSessionId ? model.views[model.activeSessionId] : null
  const activeWin = activeSession?.windows.find((w) => w.window_id === activeSession.active_window_id)
  const focusedBlockId = activeWin?.focused_block_id ?? null

  const sections = useMemo(() => {
    return GROUP_META.map((meta) => {
      const items = grouped[meta.state].filter((it) => {
        if (!q) return true
        return [
          it.blockLabel,
          it.sessionLabel,
          it.windowLabel,
          it.record?.app || '',
          it.record?.title || '',
          it.record?.msg || '',
          it.record?.kind || '',
        ]
          .join(' ')
          .toLowerCase()
          .includes(q)
      })
      return { meta, items }
    }).filter((sec) => sec.items.length > 0)
  }, [grouped, q])

  if (sections.length === 0) {
    return (
      <div className="flex flex-col items-center gap-2 px-3 py-10 text-center">
        <Activity className="text-muted-foreground/50 size-5" />
        <div className="text-muted-foreground text-xs">
          {q ? t('activity.noMatch') : t('activity.empty')}
        </div>
      </div>
    )
  }

  const jumpTo = (item: ActivityGroupItem) => {
    void appStore.focusBlock(item.sessionId, item.blockId)
    onAfterSelect?.()
  }

  const now = Date.now()

  return (
    <div className="flex flex-col gap-3">
      {sections.map(({ meta, items }) => (
        <div key={meta.state} className="flex flex-col gap-0.5">
          <div className="flex items-center justify-between px-1.5 py-0.5">
            <span
              className={cn(
                'inline-flex items-center gap-1.5 rounded-full px-2 py-0.5 text-[10.5px] font-medium',
                meta.pillClass,
              )}
            >
              <StatusDot state={meta.dotState} className="size-1.5" />
              <span>{t(meta.labelKey)}</span>
            </span>
            <span className="text-muted-foreground/60 font-mono text-[10.5px] tabular-nums">
              {items.length}
            </span>
          </div>

          {items.map((item) => {
            const isActive = item.blockId === focusedBlockId
            const prog = item.record?.effective_app || item.record?.app || 'shell'
            const detail =
              item.record?.msg ||
              item.record?.title ||
              (item.record?.kind && item.record.kind !== 'none' ? item.record.kind : '') ||
              `${item.sessionLabel} / ${item.windowLabel}`
            const hasProgress = item.progress !== null || item.progressState === 'indeterminate'
            const progressIndeterminate = item.progressState === 'indeterminate'
            const recentBell = Boolean(item.lastBellAt && now - item.lastBellAt < 15_000)
            const barTone =
              item.progressState === 'error'
                ? 'bg-[var(--bad)]'
                : item.progressState === 'paused' || item.progressState === 'warning'
                  ? 'bg-[var(--warn)]'
                  : 'bg-[var(--info)]'

            return (
              <button
                key={item.blockId}
                type="button"
                onClick={() => jumpTo(item)}
                className={cn(
                  'relative flex w-full cursor-pointer items-start gap-2 overflow-hidden rounded-[8px] px-2.5 py-1.5 text-left transition-colors',
                  isActive
                    ? 'bg-[var(--onyx-selected)] text-foreground font-medium'
                    : 'text-foreground/80 hover:bg-[var(--onyx-selected)]/65 hover:text-foreground',
                )}
              >
                <span className="relative mt-[2px] flex size-[18px] shrink-0 items-center justify-center">
                  <ProgramIcon program={prog} size="xs" />
                  <span className="bg-[var(--worktree-sidebar)] absolute -right-0.5 -bottom-0.5 rounded-full p-[1px]">
                    <StatusDot state={meta.dotState} className="size-1.5" />
                  </span>
                </span>

                <span className="flex min-w-0 flex-1 flex-col gap-0.5">
                  <span className="flex items-center gap-1.5">
                    <span className="min-w-0 truncate text-[12.5px] leading-4">{item.blockLabel}</span>
                    {recentBell && (
                      <Bell
                        className="kore-bell-pulse size-2.5 shrink-0 text-[var(--warn)]"
                        aria-label={t('activity.bell')}
                      />
                    )}
                    {item.unread && !isActive && (
                      <span
                        className="size-1.5 shrink-0 rounded-full bg-[var(--st-done)]"
                        title={t('sidebar.unread')}
                        aria-label={t('sidebar.unread')}
                      />
                    )}
                    {hasProgress && (
                      <span className="bg-foreground/[0.07] text-muted-foreground ml-auto inline-flex shrink-0 items-center gap-1 rounded px-1 py-0.2 font-mono text-[9.5px] tabular-nums">
                        <ProgressPie progress={item.progress} state={item.progressState} />
                        <span>{item.progress !== null ? `${item.progress}%` : '…'}</span>
                      </span>
                    )}
                    {typeof item.exitCode === 'number' && item.exitCode !== 0 && (
                      <span className="bg-[var(--bad-bg)] text-[var(--bad)] shrink-0 rounded px-1 py-0.2 font-mono text-[9.5px] tabular-nums">
                        exit {item.exitCode}
                      </span>
                    )}
                  </span>
                  <span className="text-muted-foreground/75 truncate text-[10.5px] leading-3.5 font-normal">
                    {detail}
                  </span>
                </span>

                {hasProgress && (
                  <span
                    aria-hidden
                    className="pointer-events-none absolute inset-x-0 bottom-0 h-[2px] overflow-hidden bg-foreground/[0.06]"
                  >
                    {progressIndeterminate ? (
                      <span className={cn('kore-progress-indeterminate block h-full rounded-full', barTone)} />
                    ) : (
                      <span
                        className={cn('block h-full transition-[width] duration-200', barTone)}
                        style={{ width: `${Math.max(4, Math.min(100, item.progress ?? 0))}%` }}
                      />
                    )}
                  </span>
                )}
              </button>
            )
          })}
        </div>
      ))}
    </div>
  )
}
