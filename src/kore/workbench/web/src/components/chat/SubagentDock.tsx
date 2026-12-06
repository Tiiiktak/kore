import { useState } from 'react'
import { Bot, ChevronRight, ExternalLink, Loader2, Terminal } from 'lucide-react'
import type { BackgroundTaskEvent, SubagentSummary } from '@/lib/chat/events'
import { cn } from '@/lib/utils'

function stateLabel(state: string): string {
  switch (state) {
    case 'working':
      return '运行中'
    case 'failed':
      return '失败'
    case 'stopped':
      return '已停止'
    case 'completed':
      return '已完成'
    default:
      return '空闲'
  }
}

export interface SubagentDockProps {
  subagents: SubagentSummary[]
  activeBackgroundTasks?: BackgroundTaskEvent[]
  onOpenSubagent: (agentId: string) => void
}

/**
 * Orca-style docked Workers/Subagents strip above the ChatComposer.
 * Surfaces all subagents discovered for the current main session (even if they spawned
 * earlier in a multi-MB transcript like kore-wqf2) plus any active background tasks.
 */
export function SubagentDock({
  subagents,
  activeBackgroundTasks = [],
  onOpenSubagent,
}: SubagentDockProps) {
  const [open, setOpen] = useState(false)
  const totalSubagents = subagents.length
  const totalBg = activeBackgroundTasks.length
  if (totalSubagents === 0 && totalBg === 0) return null

  const workingAgents = subagents.filter((s) => s.state === 'working').length
  const hasWorking = workingAgents > 0 || totalBg > 0

  const headerParts: string[] = []
  if (totalSubagents > 0) {
    headerParts.push(
      workingAgents > 0
        ? `${totalSubagents} 个子 Agent（${workingAgents} 运行中）`
        : `${totalSubagents} 个子 Agent`,
    )
  }
  if (totalBg > 0) {
    headerParts.push(`${totalBg} 个后台任务运行中`)
  }

  return (
    <div
      data-chat-subagent-dock=""
      className="mb-2 overflow-hidden rounded-xl border border-chat-composer-border bg-chat-composer-surface/85"
    >
      <button
        type="button"
        aria-expanded={open}
        onClick={() => setOpen((v) => !v)}
        className="flex w-full items-center gap-2 px-3 py-1.5 text-left text-xs text-chat-foreground-faint transition-colors hover:bg-accent/60 hover:text-chat-foreground"
      >
        <span className="relative flex size-4 shrink-0 items-center justify-center">
          <Bot aria-hidden className="size-3.5" />
          {hasWorking && (
            <Loader2
              aria-hidden
              className="absolute -right-0.5 -bottom-0.5 size-2.5 animate-spin text-[var(--st-busy)]"
            />
          )}
        </span>
        <span className="min-w-0 flex-1 truncate font-medium text-chat-foreground">
          {headerParts.join(' · ')}
        </span>
        <span className="hidden text-[11px] text-chat-foreground-faint sm:inline">
          点击查看独立子会话
        </span>
        <ChevronRight
          aria-hidden
          className={cn('size-3.5 shrink-0 transition-transform', open && 'rotate-90')}
        />
      </button>

      {open && (
        <div className="scrollbar-sleek max-h-48 overflow-y-auto border-t border-border/60 p-1.5">
          <div className="flex flex-col gap-0.5">
            {subagents.map((sa) => {
              const working = sa.state === 'working'
              const failed = sa.state === 'failed'
              return (
                <button
                  key={sa.agent_id}
                  type="button"
                  disabled={!sa.has_transcript}
                  onClick={() => sa.has_transcript && onOpenSubagent(sa.agent_id)}
                  className={cn(
                    'flex w-full items-center gap-2 rounded-lg px-2 py-1.5 text-left text-xs transition-colors',
                    sa.has_transcript
                      ? 'cursor-pointer hover:bg-accent/70'
                      : 'cursor-default opacity-70',
                  )}
                >
                  <span
                    className={cn(
                      'relative inline-block size-1.5 shrink-0 rounded-full',
                      working
                        ? 'bg-[var(--st-busy)] text-[var(--st-busy)] kore-pulse'
                        : failed
                          ? 'bg-destructive'
                          : 'bg-[var(--ok)]',
                    )}
                  />
                  <div className="min-w-0 flex-1">
                    <div className="flex items-center gap-1.5">
                      <span className="truncate font-medium text-chat-foreground">
                        {sa.label || sa.name || sa.agent_id}
                      </span>
                      {sa.agent_type && sa.agent_type !== sa.label && (
                        <span className="shrink-0 rounded bg-muted px-1 py-0.5 font-mono text-[10px] text-chat-foreground-faint">
                          {sa.agent_type}
                        </span>
                      )}
                      {sa.model && (
                        <span className="hidden shrink-0 font-mono text-[10px] text-chat-foreground-faint md:inline">
                          {sa.model}
                        </span>
                      )}
                    </div>
                    {sa.description && (
                      <div className="truncate text-[11px] text-chat-foreground-faint">
                        {sa.description}
                      </div>
                    )}
                  </div>
                  <span className="shrink-0 text-[11px] tabular-nums text-chat-foreground-faint">
                    {stateLabel(sa.state)}
                  </span>
                  {sa.has_transcript && (
                    <ExternalLink className="size-3 shrink-0 text-chat-foreground-faint" />
                  )}
                </button>
              )
            })}

            {activeBackgroundTasks.map((bt) => (
              <div
                key={bt.task_id || bt.id}
                className="flex items-center gap-2 rounded-lg px-2 py-1.5 text-xs text-chat-foreground-faint"
              >
                <span className="relative inline-block size-1.5 shrink-0 rounded-full bg-[var(--st-busy)] text-[var(--st-busy)] kore-pulse" />
                <Terminal className="size-3 shrink-0" />
                <span className="min-w-0 flex-1 truncate text-chat-foreground">
                  {bt.label || bt.command || bt.task_id}
                </span>
                <span className="shrink-0 text-[11px]">后台运行中</span>
              </div>
            ))}
          </div>
        </div>
      )}
    </div>
  )
}
