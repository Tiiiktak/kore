import { useMemo, useState } from 'react'
import {
  Bot,
  ChevronRight,
  CornerDownRight,
  ExternalLink,
  Loader2,
  Square,
  Terminal,
} from 'lucide-react'
import type { BackgroundTaskEvent, SubagentSummary } from '@/lib/chat/events'
import { cn } from '@/lib/utils'

export type SubagentDockItem = SubagentSummary & {
  parent_agent_id?: string
  current_tool?: string
  tool_uses?: number
}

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

function orderWithParents(items: SubagentDockItem[]): Array<{ item: SubagentDockItem; nested: boolean }> {
  const byId = new Map<string, SubagentDockItem>()
  for (const sa of items) byId.set(sa.agent_id, sa)

  const childrenMap = new Map<string, SubagentDockItem[]>()
  const roots: SubagentDockItem[] = []
  for (const sa of items) {
    const pid = sa.parent_agent_id
    if (pid && pid !== sa.agent_id && byId.has(pid)) {
      const list = childrenMap.get(pid) ?? []
      list.push(sa)
      childrenMap.set(pid, list)
    } else {
      roots.push(sa)
    }
  }

  const out: Array<{ item: SubagentDockItem; nested: boolean }> = []
  const visited = new Set<string>()
  const visit = (sa: SubagentDockItem, nested: boolean) => {
    if (visited.has(sa.agent_id)) return
    visited.add(sa.agent_id)
    out.push({ item: sa, nested: nested || Boolean(sa.parent_agent_id) })
    const kids = childrenMap.get(sa.agent_id)
    if (kids) {
      for (const k of kids) visit(k, true)
    }
  }
  for (const r of roots) visit(r, false)
  for (const sa of items) {
    if (!visited.has(sa.agent_id)) visit(sa, Boolean(sa.parent_agent_id))
  }
  return out
}

export interface SubagentDockProps {
  subagents: SubagentDockItem[]
  activeBackgroundTasks?: BackgroundTaskEvent[]
  onOpenSubagent: (agentId: string) => void
  onStopSubagent?: (agentId: string) => void
}

/**
 * Docked Workers/Subagents strip above the ChatComposer.
 * Surfaces all subagents discovered for the current main session plus any active background tasks.
 */
export function SubagentDock({
  subagents,
  activeBackgroundTasks = [],
  onOpenSubagent,
  onStopSubagent,
}: SubagentDockProps) {
  const [open, setOpen] = useState(false)
  const orderedSubagents = useMemo(() => orderWithParents(subagents), [subagents])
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
        className="flex w-full items-center gap-2.5 px-3.5 py-2 text-left text-[13px] text-chat-foreground-faint transition-colors hover:bg-accent/60 hover:text-chat-foreground"
      >
        <span className="relative flex size-4 shrink-0 items-center justify-center">
          <Bot aria-hidden className="size-4" />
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
        <span className="hidden text-xs text-chat-foreground-faint sm:inline">
          点击查看独立子会话
        </span>
        <ChevronRight
          aria-hidden
          className={cn('size-4 shrink-0 transition-transform', open && 'rotate-90')}
        />
      </button>

      {open && (
        <div className="scrollbar-sleek max-h-48 overflow-y-auto border-t border-border/60 p-1.5">
          <div className="flex flex-col gap-0.5">
            {orderedSubagents.map(({ item: sa, nested }) => {
              const working = sa.state === 'working'
              const failed = sa.state === 'failed'
              const canStop = Boolean(working && onStopSubagent)
              const liveSubtitle =
                working && sa.current_tool
                  ? `正在执行 ${sa.current_tool}…`
                  : sa.description || ''
              const hasToolsCount =
                typeof sa.tool_uses === 'number' && Number.isFinite(sa.tool_uses) && sa.tool_uses > 0

              return (
                <div
                  key={sa.agent_id}
                  className={cn(
                    'flex items-center gap-1 rounded-lg transition-colors',
                    nested && 'ml-4 border-l border-border/60 pl-1.5',
                    sa.has_transcript ? 'hover:bg-accent/70' : 'opacity-70',
                  )}
                >
                  <button
                    type="button"
                    disabled={!sa.has_transcript}
                    onClick={() => sa.has_transcript && onOpenSubagent(sa.agent_id)}
                    className={cn(
                      'flex min-w-0 flex-1 items-center gap-2 rounded-lg px-2 py-1.5 text-left text-xs',
                      sa.has_transcript ? 'cursor-pointer' : 'cursor-default',
                    )}
                  >
                    {nested && (
                      <CornerDownRight
                        aria-hidden
                        className="size-3 shrink-0 text-chat-foreground-faint/70"
                      />
                    )}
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
                        <span className="truncate text-[13px] font-medium text-chat-foreground">
                          {sa.label || sa.name || sa.agent_id}
                        </span>
                        {sa.agent_type && sa.agent_type !== sa.label && (
                          <span className="shrink-0 rounded bg-muted px-1.5 py-0.5 font-mono text-[11px] text-chat-foreground-faint">
                            {sa.agent_type}
                          </span>
                        )}
                        {hasToolsCount && (
                          <span className="shrink-0 font-mono text-[11px] tabular-nums text-chat-foreground-faint">
                            {sa.tool_uses} 工具
                          </span>
                        )}
                        {sa.model && (
                          <span className="hidden shrink-0 font-mono text-[11px] text-chat-foreground-faint md:inline">
                            {sa.model}
                          </span>
                        )}
                      </div>
                      {liveSubtitle && (
                        <div
                          className={cn(
                            'truncate text-xs text-chat-foreground-faint',
                            working && sa.current_tool && 'font-mono',
                          )}
                        >
                          {liveSubtitle}
                        </div>
                      )}
                    </div>
                    <span className="shrink-0 text-xs tabular-nums text-chat-foreground-faint">
                      {stateLabel(sa.state)}
                    </span>
                    {sa.has_transcript && (
                      <ExternalLink className="size-3.5 shrink-0 text-chat-foreground-faint" />
                    )}
                  </button>

                  {canStop && (
                    <button
                      type="button"
                      onClick={() => onStopSubagent?.(sa.agent_id)}
                      title="停止子 Agent"
                      aria-label={`停止子 Agent ${sa.label || sa.agent_id}`}
                      className="mr-1.5 flex size-6 shrink-0 items-center justify-center rounded-md text-chat-foreground-faint transition-colors hover:bg-destructive/10 hover:text-destructive"
                    >
                      <Square className="size-2.5 fill-current" />
                    </button>
                  )}
                </div>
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
