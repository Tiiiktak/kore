import { useState } from 'react'
import { ChevronRight, ExternalLink, Terminal } from 'lucide-react'
import type { BackgroundTaskEvent } from '@/lib/chat/events'
import { cn } from '@/lib/utils'

function formatDurationMs(ms?: number): string {
  if (typeof ms !== 'number' || !Number.isFinite(ms) || ms <= 0) return ''
  const s = Math.round(ms / 1000)
  if (s < 60) return `${s}s`
  const m = Math.floor(s / 60)
  const rem = s % 60
  return rem > 0 ? `${m}m ${rem}s` : `${m}m`
}

function statusText(state: string, exitCode?: number): string {
  if (state === 'working') return '运行中'
  if (state === 'failed') {
    return typeof exitCode === 'number' && exitCode !== 0 ? `失败 (exit ${exitCode})` : '失败'
  }
  if (state === 'stopped') return '已停止'
  return '已完成'
}

function lastNonEmptyLine(text?: string): string {
  if (!text) return ''
  const lines = text.trim().split('\n')
  for (let i = lines.length - 1; i >= 0; i--) {
    const ln = lines[i].trim()
    if (ln) return ln
  }
  return ''
}

/**
 * Durable background task row (`Bash(run_in_background)`, `Monitor`,
 * `<task-notification>`). Keeps background shell/monitor output quiet and expandable
 * instead of polluting the main stream with raw XML user bubbles.
 */
export function BackgroundTaskRow({
  event,
  onOpenFile,
}: {
  event: BackgroundTaskEvent
  onOpenFile?: (path: string) => void
}) {
  const [open, setOpen] = useState(false)
  const working = event.state === 'working'
  const failed = event.state === 'failed'
  const stopped = event.state === 'stopped'

  const hasDetail = Boolean(
    event.command?.trim() || event.output?.trim() || event.output_file?.trim(),
  )
  const duration = formatDurationMs(event.duration_ms)
  const status = [statusText(event.state, event.exit_code), duration].filter(Boolean).join(' · ')
  const collapsedErrLine = failed && !open ? lastNonEmptyLine(event.output) : ''

  const dotCls = working
    ? 'bg-[var(--st-busy)] text-[var(--st-busy)] kore-pulse'
    : failed
      ? 'bg-destructive'
      : stopped
        ? 'bg-[var(--warn)]'
        : 'bg-[var(--ok)]'

  const headerContent = (
    <>
      <span className="flex w-3.5 shrink-0 items-center justify-center">
        <span className={cn('relative inline-block size-1.5 rounded-full', dotCls)} />
      </span>
      <Terminal aria-hidden className="size-3 shrink-0 text-chat-foreground-faint" />
      <span
        className="min-w-0 flex-1 truncate text-[12.5px] text-chat-foreground/85"
        title={event.label || event.command || event.task_id}
      >
        {event.label || event.command || event.task_id}
      </span>
      <span
        className={cn(
          'ml-2 shrink-0 text-[11.5px] tabular-nums',
          failed ? 'text-destructive' : 'text-chat-foreground-faint',
        )}
      >
        {status}
      </span>
    </>
  )

  return (
    <div className="min-w-0 py-0.5 text-chat-foreground-faint">
      {hasDetail ? (
        <button
          type="button"
          aria-expanded={open}
          onClick={() => setOpen((v) => !v)}
          className="flex min-h-6 w-full min-w-0 items-center gap-1.5 rounded-md px-1 py-0.5 text-left transition-colors hover:bg-accent/55"
        >
          {headerContent}
          <ChevronRight
            aria-hidden
            className={cn(
              'size-3.5 shrink-0 text-chat-foreground-faint transition-transform',
              open && 'rotate-90',
            )}
          />
        </button>
      ) : (
        <div className="flex min-h-6 min-w-0 items-center gap-1.5 px-1 py-0.5">{headerContent}</div>
      )}

      {event.summary && event.summary !== event.label && (
        <p className={cn('mt-0.5 pl-6 text-xs break-words', failed && 'text-destructive')}>
          {event.summary}
        </p>
      )}

      {collapsedErrLine && (
        <p className="mt-0.5 truncate pl-6 font-mono text-[11.5px] text-destructive">
          {collapsedErrLine}
        </p>
      )}

      {open && hasDetail && (
        <div className="mt-1 pl-6">
          <div className="scrollbar-sleek max-h-64 overflow-auto rounded-lg border border-chat-code-border bg-chat-code-surface font-mono text-[11.5px] leading-relaxed">
            {event.command && (
              <div className="whitespace-pre-wrap break-all border-b border-chat-code-border px-2.5 py-1.5 text-chat-foreground">
                <span aria-hidden className="select-none text-chat-foreground-faint">
                  ${' '}
                </span>
                {event.command}
              </div>
            )}
            {event.output && (
              <pre
                className={cn(
                  'whitespace-pre-wrap break-words px-2.5 py-1.5 font-mono',
                  failed ? 'text-destructive' : 'text-chat-foreground-faint',
                )}
              >
                {event.output}
              </pre>
            )}
            {event.output_file && (
              <div className="flex items-center justify-between gap-2 border-t border-chat-code-border/70 px-2.5 py-1 text-[10.5px] text-chat-foreground-faint">
                <span className="min-w-0 truncate" title={event.output_file}>
                  输出日志：{event.output_file}
                </span>
                {onOpenFile && (
                  <button
                    type="button"
                    onClick={() => onOpenFile(event.output_file!)}
                    className="inline-flex shrink-0 items-center gap-1 rounded px-1.5 py-0.5 text-[10.5px] font-medium text-chat-foreground hover:bg-accent"
                  >
                    <ExternalLink className="size-2.5" />
                    <span>打开日志</span>
                  </button>
                )}
              </div>
            )}
          </div>
        </div>
      )}
    </div>
  )
}
