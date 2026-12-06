import { useState } from 'react'
import {
  AlertCircle,
  CalendarClock,
  Check,
  ChevronRight,
  Compass,
  Copy,
  Eraser,
  Gauge,
  Info,
  Minimize2,
  Play,
  RefreshCw,
  SquareSlash,
  Terminal,
} from 'lucide-react'
import type { NoticeEvent } from '@/lib/chat/events'
import { copyText } from '@/lib/clipboard'
import { cn } from '@/lib/utils'
import { Button } from '@/components/ui/button'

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

function formatRetryAfter(sec?: number): string {
  if (typeof sec !== 'number' || !Number.isFinite(sec) || sec <= 0) return ''
  const s = Math.round(sec)
  if (s < 60) return `约 ${s} 秒后可重试`
  const m = Math.floor(s / 60)
  const rem = s % 60
  if (m < 60) return rem > 0 ? `约 ${m} 分 ${rem} 秒后可重试` : `约 ${m} 分钟后可重试`
  const h = Math.floor(m / 60)
  const rm = m % 60
  return rm > 0 ? `约 ${h} 小时 ${rm} 分钟后可重试` : `约 ${h} 小时后可重试`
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
    case 'scheduled_run':
      return <CalendarClock aria-hidden className="size-3 shrink-0" />
    case 'plan_mode':
      return <Compass aria-hidden className="size-3 shrink-0" />
    case 'usage_limit':
      return <Gauge aria-hidden className="size-3 shrink-0" />
    case 'command_output':
      return <Terminal aria-hidden className="size-3 shrink-0" />
    default:
      return <Info aria-hidden className="size-3 shrink-0" />
  }
}

function CommandOutputCard({ event }: { event: NoticeEvent }) {
  const detail = (event.detail || '').trim()
  const lineCount = detail ? detail.split('\n').length : 0
  const [open, setOpen] = useState(lineCount > 0 && lineCount <= 10)
  const [copied, setCopied] = useState(false)

  const onCopy = async () => {
    const payload = detail || event.label || ''
    if (!payload) return
    const ok = await copyText(payload)
    if (ok) {
      setCopied(true)
      setTimeout(() => setCopied(false), 1400)
    }
  }

  return (
    <div
      data-chat-command-output=""
      className="min-w-0 overflow-hidden rounded-xl border border-chat-code-border bg-chat-code-surface/80"
    >
      <div className="flex min-h-8 items-center gap-2 px-3 py-1.5">
        <button
          type="button"
          disabled={!detail}
          aria-expanded={detail ? open : undefined}
          onClick={() => detail && setOpen((v) => !v)}
          className={cn(
            'flex min-w-0 flex-1 items-center gap-2 rounded-md text-left text-xs focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring',
            detail ? 'cursor-pointer' : 'cursor-default',
          )}
        >
          <Terminal aria-hidden className="size-3.5 shrink-0 text-chat-foreground-faint" />
          {event.command && (
            <span className="shrink-0 rounded bg-chat-inline-code-surface px-1.5 py-0.5 font-mono text-[11px] font-medium text-chat-foreground-strong">
              {event.command}
            </span>
          )}
          <span className="min-w-0 truncate text-chat-foreground-faint">
            {event.label || '命令输出'}
          </span>
          {detail && !open && (
            <span className="shrink-0 text-[11px] tabular-nums text-chat-foreground-faint/80">
              ({lineCount} 行)
            </span>
          )}
          {detail && (
            <ChevronRight
              aria-hidden
              className={cn(
                'ml-auto size-3.5 shrink-0 text-chat-foreground-faint transition-transform',
                open && 'rotate-90',
              )}
            />
          )}
        </button>

        {detail && (
          <button
            type="button"
            onClick={onCopy}
            aria-label="复制输出"
            title="复制输出"
            className="flex size-6 shrink-0 items-center justify-center rounded-md text-chat-foreground-faint transition-colors hover:bg-accent hover:text-chat-foreground"
          >
            {copied ? (
              <Check className="size-3 text-[var(--ok)]" />
            ) : (
              <Copy className="size-3" />
            )}
          </button>
        )}
      </div>

      {open && detail && (
        <pre className="scrollbar-sleek max-h-64 overflow-auto border-t border-chat-code-border/60 px-3 py-2 font-mono text-[12px] leading-[1.55] whitespace-pre-wrap break-words text-chat-foreground">
          {detail}
        </pre>
      )}
    </div>
  )
}

function UsageLimitCard({
  event,
  onContinue,
}: {
  event: NoticeEvent
  onContinue?: () => void
}) {
  const retryHint = formatRetryAfter(event.retry_after_s)
  const canContinue = Boolean(event.can_continue && onContinue)

  return (
    <div
      data-chat-usage-limit=""
      className="rounded-xl border border-[var(--warn)]/35 bg-[var(--warn-bg)]/55 px-3.5 py-3 text-xs text-chat-foreground"
    >
      <div className="flex items-start gap-2.5">
        <Gauge aria-hidden className="mt-0.5 size-4 shrink-0 text-[var(--warn)]" />
        <div className="min-w-0 flex-1">
          <div className="font-medium text-chat-foreground-strong">
            {event.label || '已达到配额或速率限制'}
          </div>
          {event.detail && (
            <p className="mt-1 whitespace-pre-wrap break-words text-chat-foreground-faint">
              {event.detail}
            </p>
          )}
          {(event.reset_at || retryHint) && (
            <div className="mt-1.5 flex flex-wrap items-center gap-2 text-[11px] tabular-nums text-[var(--warn)]">
              {event.reset_at && <span>重置时间：{event.reset_at}</span>}
              {retryHint && <span>{retryHint}</span>}
            </div>
          )}
        </div>
        {canContinue && (
          <Button
            type="button"
            size="sm"
            onClick={onContinue}
            className="h-7 shrink-0 gap-1 rounded-lg bg-foreground px-2.5 text-xs text-background hover:bg-foreground/90"
          >
            <Play className="size-3 fill-current" />
            继续
          </Button>
        )}
      </div>
    </div>
  )
}

function summarizeNoticeDetail(detail: string): string {
  const firstLine = detail
    .split('\n')
    .map((line) => line.trim())
    .find((line) => line.length > 0)
  if (!firstLine) return ''
  return firstLine.replace(/\s+/g, ' ')
}

function CollapsibleNoticeCard({
  event,
  sizes,
  showInlineContinue,
  onContinue,
}: {
  event: NoticeEvent
  sizes: string
  showInlineContinue: boolean
  onContinue?: () => void
}) {
  const detail = (event.detail || '').trim()
  const preview = summarizeNoticeDetail(detail)
  const [open, setOpen] = useState(false)
  const [copied, setCopied] = useState(false)

  const isError = event.tone === 'error'
  const isWarn = event.tone === 'warn'

  const cardCls = isError
    ? 'border-destructive/30 bg-destructive/5'
    : isWarn
      ? 'border-[var(--warn)]/35 bg-[var(--warn-bg)]/45'
      : 'border-chat-code-border bg-chat-composer-surface/65'

  const accentCls = isError
    ? 'text-destructive'
    : isWarn
      ? 'text-[var(--warn)]'
      : 'text-chat-foreground-strong'

  const iconCls = isError
    ? 'text-destructive'
    : isWarn
      ? 'text-[var(--warn)]'
      : 'text-chat-foreground-faint'

  const onCopy = async () => {
    const payload = detail || event.label || ''
    if (!payload) return
    const ok = await copyText(payload)
    if (ok) {
      setCopied(true)
      setTimeout(() => setCopied(false), 1400)
    }
  }

  return (
    <div
      data-chat-notice-card=""
      data-notice-kind={event.kind}
      className={cn('min-w-0 overflow-hidden rounded-xl border transition-colors', cardCls)}
    >
      <div className="flex min-h-8.5 min-w-0 items-center gap-1.5 px-2.5 py-1.5">
        <button
          type="button"
          aria-expanded={open}
          onClick={() => setOpen((v) => !v)}
          className="flex min-w-0 flex-1 cursor-pointer items-center gap-2 rounded-md text-left text-xs focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
        >
          <span className={cn('inline-flex shrink-0 items-center', iconCls)}>
            <NoticeIcon kind={event.kind} tone={event.tone} />
          </span>
          <span className={cn('max-w-[45%] shrink-0 truncate font-medium', accentCls)}>
            {event.label}
          </span>
          {sizes && (
            <span className="shrink-0 text-[11px] tabular-nums text-chat-foreground-faint">
              {sizes}
            </span>
          )}
          {preview && !open && (
            <span className="min-w-0 flex-1 truncate text-[12px] text-chat-foreground-faint">
              {preview}
            </span>
          )}
          <ChevronRight
            aria-hidden
            className={cn(
              'ml-auto size-3.5 shrink-0 text-chat-foreground-faint transition-transform',
              open && 'rotate-90',
            )}
          />
        </button>

        {showInlineContinue && onContinue && (
          <button
            type="button"
            onClick={onContinue}
            className="inline-flex h-6 shrink-0 items-center gap-1 rounded-full border border-border bg-chat-composer-surface px-2 text-[11px] font-medium text-chat-foreground transition-colors hover:bg-accent"
          >
            <Play className="size-2.5 fill-current" />
            继续
          </button>
        )}

        <button
          type="button"
          onClick={onCopy}
          aria-label="复制通知内容"
          title="复制通知内容"
          className="flex size-6 shrink-0 items-center justify-center rounded-md text-chat-foreground-faint transition-colors hover:bg-accent hover:text-chat-foreground"
        >
          {copied ? (
            <Check className="size-3 text-[var(--ok)]" />
          ) : (
            <Copy className="size-3" />
          )}
        </button>
      </div>

      {open && (
        <div className="scrollbar-sleek max-h-80 overflow-y-auto border-t border-chat-code-border/60 bg-background/40 px-3 py-2.5 text-[12.5px] leading-[1.6] whitespace-pre-wrap break-words text-chat-foreground select-text">
          {detail}
        </div>
      )}
    </div>
  )
}

/**
 * Calm lifecycle notice renderer: renders centered dividers for short notices (compaction,
 * context clear, plan mode, short interruptions), collapsible cards for long or multi-line
 * notices, and structured cards for command outputs and usage/rate limits.
 */
export function NoticeRow({
  event,
  onContinue,
}: {
  event: NoticeEvent
  onContinue?: () => void
}) {
  if (event.kind === 'command_output') {
    return <CommandOutputCard event={event} />
  }

  if (event.kind === 'usage_limit') {
    return <UsageLimitCard event={event} onContinue={onContinue} />
  }

  const sizes = formatCompactionSizes(event.tokens_before, event.tokens_after)
  const showInlineContinue = Boolean(
    event.kind === 'interrupted' && event.can_continue && onContinue,
  )
  const trimmedDetail = (event.detail || '').trim()
  const isLongDetail =
    trimmedDetail.length > 0 && (trimmedDetail.length > 90 || trimmedDetail.includes('\n'))

  if (isLongDetail) {
    return (
      <CollapsibleNoticeCard
        event={event}
        sizes={sizes}
        showInlineContinue={showInlineContinue}
        onContinue={onContinue}
      />
    )
  }

  const isError = event.tone === 'error'
  const isWarn = event.tone === 'warn'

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
          {!sizes && event.detail && <span className="opacity-80"> · {event.detail}</span>}
        </span>
        {showInlineContinue && (
          <button
            type="button"
            onClick={onContinue}
            className="ml-1 inline-flex h-5.5 shrink-0 items-center gap-1 rounded-full border border-border bg-chat-composer-surface px-2 text-[11px] font-medium text-chat-foreground transition-colors hover:bg-accent"
          >
            <Play className="size-2.5 fill-current" />
            继续
          </button>
        )}
      </span>
      <span
        aria-hidden
        className={cn('h-px w-8 shrink-0 bg-gradient-to-l from-transparent', ruleCls)}
      />
    </div>
  )
}
