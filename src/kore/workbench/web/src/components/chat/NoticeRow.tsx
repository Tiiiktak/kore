import { AlertCircle, Eraser, Info, Minimize2, RefreshCw, SquareSlash } from 'lucide-react'
import type { NoticeEvent } from '@/lib/chat/events'
import { cn } from '@/lib/utils'

function formatTokenCount(n: number): string {
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(1)}M`
  if (n >= 1_000) return `${(n / 1_000).toFixed(n >= 100_000 ? 0 : 1)}k`
  return String(n)
}

function formatCompactionSizes(before?: number, after?: number): string {
  const hasBefore = typeof before === 'number' && Number.isFinite(before) && before > 0
  const hasAfter = typeof after === 'number' && Number.isFinite(after) && after > 0
  if (hasBefore && hasAfter) {
    return `${formatTokenCount(before)} → ${formatTokenCount(after)} tokens`
  }
  if (hasBefore) {
    return `${formatTokenCount(before)} tokens`
  }
  if (hasAfter) {
    return `${formatTokenCount(after)} tokens`
  }
  return ''
}

function NoticeIcon({ kind, tone }: { kind: string; tone?: string }) {
  if (tone === 'error') return <AlertCircle aria-hidden className="size-3 shrink-0" />
  switch (kind) {
    case 'compaction':
      return <Minimize2 aria-hidden className="size-3 shrink-0" />
    case 'context_clear':
      return <Eraser aria-hidden className="size-3 shrink-0" />
    case 'api_retry':
      return <RefreshCw aria-hidden className="size-3 shrink-0" />
    case 'interrupted':
      return <SquareSlash aria-hidden className="size-3 shrink-0" />
    default:
      return <Info aria-hidden className="size-3 shrink-0" />
  }
}

/**
 * Orca-style centered lifecycle divider: marks compaction boundaries, context clears,
 * retries, and interrupted turns without cluttering the conversation with fake bubbles.
 */
export function NoticeRow({ event }: { event: NoticeEvent }) {
  const isError = event.tone === 'error'
  const isWarn = event.tone === 'warn'
  const sizes = formatCompactionSizes(event.tokens_before, event.tokens_after)

  const ruleCls = isError
    ? 'to-destructive/40'
    : isWarn
      ? 'to-[var(--warn)]/45'
      : 'to-foreground/20 dark:to-foreground/15'

  const textCls = isError
    ? 'text-destructive'
    : isWarn
      ? 'text-[var(--warn)]'
      : 'text-chat-foreground-faint'

  const ariaLabel = [event.label, sizes, event.detail].filter(Boolean).join(' · ')

  return (
    <div
      role="separator"
      aria-label={ariaLabel}
      title={event.detail || undefined}
      className={cn('flex items-center justify-center gap-2.5 py-1.5 text-xs select-none', textCls)}
    >
      <span
        aria-hidden
        className={cn('h-px w-8 shrink-0 bg-gradient-to-r from-transparent', ruleCls)}
      />
      <span className="inline-flex min-w-0 items-center gap-1.5">
        <NoticeIcon kind={event.kind} tone={event.tone} />
        <span className={cn(isError ? 'break-words' : 'truncate')}>
          {event.label}
          {sizes && <span className="tabular-nums opacity-85"> · {sizes}</span>}
          {!sizes && event.detail && (
            <span className="opacity-80"> · {event.detail}</span>
          )}
        </span>
      </span>
      <span
        aria-hidden
        className={cn('h-px w-8 shrink-0 bg-gradient-to-l from-transparent', ruleCls)}
      />
    </div>
  )
}
