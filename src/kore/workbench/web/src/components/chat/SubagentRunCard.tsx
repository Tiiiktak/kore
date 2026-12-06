import { useEffect, useState } from 'react'
import { Bot, ChevronRight, ExternalLink, Loader2, Square, XCircle } from 'lucide-react'
import type { SubagentUpdateEvent } from '@/lib/chat/events'
import { cn } from '@/lib/utils'
import { MarkdownMessage } from './MarkdownMessage'

function fmtTokens(n?: number): string {
  if (typeof n !== 'number' || !Number.isFinite(n) || n <= 0) return ''
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(1)}M tokens`
  if (n >= 1_000) return `${(n / 1_000).toFixed(1)}k tokens`
  return `${n} tokens`
}

function fmtToolUses(n?: number): string {
  if (typeof n !== 'number' || !Number.isFinite(n) || n <= 0) return ''
  return `${n} 次工具`
}

function fmtDuration(sec: number): string {
  const s = Math.max(0, Math.round(sec))
  if (s < 60) return `${s}s`
  const m = Math.floor(s / 60)
  const rem = s % 60
  return rem > 0 ? `${m}m ${rem}s` : `${m}m`
}

function SubagentElapsed({
  startedAtSec,
  durationMs,
  working,
}: {
  startedAtSec?: number
  durationMs?: number
  working: boolean
}) {
  const [nowSec, setNowSec] = useState(() => Math.floor(Date.now() / 1000))
  useEffect(() => {
    if (!working) return
    const t = setInterval(() => setNowSec(Math.floor(Date.now() / 1000)), 1000)
    return () => clearInterval(t)
  }, [working])

  if (!working && typeof durationMs === 'number' && durationMs > 0) {
    return <span className="tabular-nums">{fmtDuration(durationMs / 1000)}</span>
  }
  if (working && startedAtSec && startedAtSec > 0) {
    return <span className="tabular-nums">{fmtDuration(Math.max(0, nowSec - startedAtSec))}</span>
  }
  return null
}

function stateBadgeText(state: string): string {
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

function SubagentSingleRow({
  agent,
  onOpenSubagent,
  onStopSubagent,
}: {
  agent: SubagentUpdateEvent
  onOpenSubagent?: (agentId: string) => void
  onStopSubagent?: (agentId: string) => void
}) {
  const [open, setOpen] = useState(false)
  const working = agent.state === 'working'
  const failed = agent.state === 'failed'
  const detailText = working ? agent.description || agent.summary || '' : ''
  const resultText = !working ? (agent.result || agent.summary || '').trim() : ''
  const toolUsesText = fmtToolUses(agent.tool_uses)
  const facts = [
    agent.agent_type && agent.agent_type !== agent.label ? agent.agent_type : null,
    agent.model || null,
    toolUsesText || null,
    fmtTokens(agent.tokens) || null,
  ]
    .filter(Boolean)
    .join(' · ')

  const hasDetails = Boolean(detailText || resultText || facts)
  const canInspect = Boolean(onOpenSubagent && agent.has_transcript && agent.agent_id)
  const canStop = Boolean(working && onStopSubagent && agent.agent_id)

  return (
    <div className="min-w-0 py-0.5 text-chat-foreground-faint">
      <div className="flex min-h-7 min-w-0 items-center gap-1.5 rounded-md px-1 py-0.5 transition-colors hover:bg-accent/55">
        <button
          type="button"
          disabled={!hasDetails}
          aria-expanded={hasDetails ? open : undefined}
          onClick={() => hasDetails && setOpen((v) => !v)}
          className={cn(
            'flex min-w-0 flex-1 items-center gap-1.5 text-left',
            hasDetails ? 'cursor-pointer' : 'cursor-default',
          )}
        >
          <span className="relative flex size-4 shrink-0 items-center justify-center">
            <Bot aria-hidden className="size-3.5 text-chat-foreground-faint" />
            {working && (
              <Loader2
                aria-hidden
                className="absolute -right-0.5 -bottom-0.5 size-2.5 animate-spin text-[var(--st-busy)]"
              />
            )}
            {failed && (
              <XCircle
                aria-hidden
                className="absolute -right-0.5 -bottom-0.5 size-2.5 text-destructive"
              />
            )}
          </span>
          <span className="min-w-0 truncate text-[13px] font-medium text-chat-foreground">
            {agent.label || agent.agent_id}
          </span>
          <span
            className={cn(
              'shrink-0 text-[11.5px] tabular-nums',
              failed
                ? 'text-destructive'
                : working
                  ? 'text-[var(--st-busy)]'
                  : 'text-chat-foreground-faint',
            )}
          >
            · {stateBadgeText(agent.state)}
            {toolUsesText && (
              <span className="text-chat-foreground-faint"> · {toolUsesText}</span>
            )}
            {(working || (agent.duration_ms && agent.duration_ms > 0)) && (
              <>
                {' · '}
                <SubagentElapsed
                  startedAtSec={agent.ts}
                  durationMs={agent.duration_ms}
                  working={working}
                />
              </>
            )}
          </span>
          {hasDetails && (
            <ChevronRight
              aria-hidden
              className={cn(
                'ml-auto size-3.5 shrink-0 text-chat-foreground-faint transition-transform',
                open && 'rotate-90',
              )}
            />
          )}
        </button>

        {canStop && (
          <button
            type="button"
            onClick={() => onStopSubagent?.(agent.agent_id)}
            title="停止子 Agent"
            aria-label={`停止子 Agent ${agent.label || agent.agent_id}`}
            className="flex size-6 shrink-0 items-center justify-center rounded-md border border-border/70 bg-background/70 text-chat-foreground-faint transition-colors hover:border-destructive/40 hover:bg-destructive/10 hover:text-destructive"
          >
            <Square className="size-2.5 fill-current" />
          </button>
        )}

        {canInspect && (
          <button
            type="button"
            onClick={() => onOpenSubagent?.(agent.agent_id)}
            title={`查看子 Agent「${agent.label}」独立会话`}
            aria-label={`查看子 Agent ${agent.label}`}
            className="inline-flex h-6 shrink-0 items-center gap-1 rounded-md border border-border/70 bg-background/70 px-2 text-[11px] font-medium text-chat-foreground transition-colors hover:bg-accent"
          >
            <span>查看</span>
            <ExternalLink className="size-3" />
          </button>
        )}
      </div>

      {working && agent.current_tool && (
        <div className="ml-6.5 truncate font-mono text-[11px] text-chat-foreground-faint">
          正在执行 {agent.current_tool}…
        </div>
      )}

      {open && hasDetails && (
        <div className="mt-1 ml-2.5 space-y-1.5 border-l border-border/70 pl-3.5 text-xs">
          {detailText && (
            <p className="whitespace-pre-wrap break-words text-chat-foreground-faint">{detailText}</p>
          )}
          {resultText && (
            <div className="scrollbar-sleek max-h-72 overflow-y-auto rounded-lg border border-border/60 bg-background/50 px-3 py-2 text-[13px] text-chat-foreground">
              <MarkdownMessage content={resultText} />
            </div>
          )}
          {facts && <p className="text-[11px] text-chat-foreground-faint">{facts}</p>}
        </div>
      )}
    </div>
  )
}

/**
 * Calm subagent run card: a lone subagent renders directly as one row;
 * multiple subagents launched in a turn collapse cleanly under one summary header.
 */
export function SubagentRunCard({
  agents,
  onOpenSubagent,
  onStopSubagent,
}: {
  agents: SubagentUpdateEvent[]
  onOpenSubagent?: (agentId: string) => void
  onStopSubagent?: (agentId: string) => void
}) {
  const [expanded, setExpanded] = useState(false)
  if (!agents || agents.length === 0) return null

  if (agents.length === 1) {
    return (
      <SubagentSingleRow
        agent={agents[0]}
        onOpenSubagent={onOpenSubagent}
        onStopSubagent={onStopSubagent}
      />
    )
  }

  const workingCount = agents.filter((a) => a.state === 'working').length
  const failedCount = agents.filter((a) => a.state === 'failed').length
  const completedCount = agents.filter((a) => a.state === 'completed').length
  const totalTokens = agents.reduce((acc, a) => acc + (a.tokens || 0), 0)
  const totalToolUses = agents.reduce((acc, a) => acc + (a.tool_uses || 0), 0)
  const working = workingCount > 0

  const summaryParts: string[] = []
  if (workingCount > 0) summaryParts.push(`${workingCount} 运行中`)
  if (completedCount > 0) summaryParts.push(`${completedCount} 已完成`)
  if (failedCount > 0) summaryParts.push(`${failedCount} 失败`)
  if (summaryParts.length === 0) summaryParts.push(`${agents.length} 个`)

  const tokenText = fmtTokens(totalTokens)
  const toolsText = fmtToolUses(totalToolUses)

  return (
    <div className="min-w-0 py-0.5 text-chat-foreground-faint">
      <button
        type="button"
        aria-expanded={expanded}
        onClick={() => setExpanded((v) => !v)}
        className="flex min-h-7 w-full min-w-0 items-center gap-1.5 rounded-md px-1 py-0.5 text-left transition-colors hover:bg-accent/55"
      >
        <span className="relative flex size-4 shrink-0 items-center justify-center">
          <Bot aria-hidden className="size-3.5 text-chat-foreground-faint" />
          {working && (
            <Loader2
              aria-hidden
              className="absolute -right-0.5 -bottom-0.5 size-2.5 animate-spin text-[var(--st-busy)]"
            />
          )}
          {!working && failedCount > 0 && (
            <XCircle
              aria-hidden
              className="absolute -right-0.5 -bottom-0.5 size-2.5 text-destructive"
            />
          )}
        </span>
        <span className="text-[13px] font-medium text-chat-foreground">
          {agents.length} 个子 Agent
        </span>
        <span className="min-w-0 truncate text-[11.5px] tabular-nums text-chat-foreground-faint">
          · {summaryParts.join(' · ')}
          {toolsText ? ` · ${toolsText}` : ''}
          {tokenText ? ` · ${tokenText}` : ''}
        </span>
        <ChevronRight
          aria-hidden
          className={cn(
            'ml-auto size-3.5 shrink-0 text-chat-foreground-faint transition-transform',
            expanded && 'rotate-90',
          )}
        />
      </button>

      {expanded && (
        <div className="mt-1 ml-2.5 flex flex-col gap-1 border-l border-border/70 pl-2.5">
          {agents.map((agent) => (
            <SubagentSingleRow
              key={agent.agent_id || agent.id}
              agent={agent}
              onOpenSubagent={onOpenSubagent}
              onStopSubagent={onStopSubagent}
            />
          ))}
        </div>
      )}
    </div>
  )
}
