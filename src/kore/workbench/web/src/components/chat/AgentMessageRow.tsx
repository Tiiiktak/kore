import { useMemo, useState } from 'react'
import { ArrowDownLeft, ArrowUpRight, ChevronRight, ExternalLink } from 'lucide-react'
import type { AgentMessageEvent } from '@/lib/chat/events'
import { cn } from '@/lib/utils'
import { MarkdownMessage } from './MarkdownMessage'

const NAMED_COLORS: Record<string, string> = {
  blue: '#3b82f6',
  cyan: '#06b6d4',
  teal: '#14b8a6',
  green: '#22c55e',
  emerald: '#10b981',
  amber: '#f59e0b',
  yellow: '#eab308',
  orange: '#f97316',
  red: '#ef4444',
  rose: '#f43f5e',
  pink: '#ec4899',
  purple: '#a855f7',
  violet: '#8b5cf6',
  indigo: '#6366f1',
  slate: '#64748b',
  gray: '#71717a',
}

function resolveAccentColor(color?: string, senderKind?: string): string {
  const raw = (color || '').trim()
  if (raw) {
    const named = NAMED_COLORS[raw.toLowerCase()]
    if (named) return named
    if (
      /^#[0-9a-fA-F]{3,8}$/.test(raw) ||
      /^rgb(a)?\([^)]+\)$/.test(raw) ||
      /^hsl(a)?\([^)]+\)$/.test(raw) ||
      /^var\(--[a-zA-Z0-9-]+\)$/.test(raw)
    ) {
      return raw
    }
  }
  switch ((senderKind || '').toLowerCase()) {
    case 'subagent':
      return 'var(--brand)'
    case 'teammate':
      return 'var(--info)'
    case 'parent':
      return 'var(--ok)'
    default:
      return 'var(--muted-foreground)'
  }
}

function kindLabel(senderKind?: string): string | null {
  switch ((senderKind || '').toLowerCase()) {
    case 'subagent':
      return '子 Agent'
    case 'teammate':
      return '协作者'
    case 'parent':
      return '父会话'
    case 'system':
      return '系统'
    default:
      return null
  }
}

function summarizeBody(summary?: string, text?: string): string {
  const src = (summary || '').trim() || (text || '').trim()
  if (!src) return ''
  const firstLine = src
    .split('\n')
    .map((l) => l.trim())
    .find((l) => l.length > 0)
  if (!firstLine) return ''
  const cleaned = firstLine.replace(/^[#>*\-\s`]+/, '').trim()
  return cleaned.length > 140 ? `${cleaned.slice(0, 140)}…` : cleaned
}

/**
 * Calm collapsible inter-agent / teammate mail card.
 * Keeps agent-to-agent messages visually distinct from human user bubbles while
 * allowing instant inspection of the full markdown body or jumping into the sender's session.
 */
export function AgentMessageRow({
  event,
  onOpenSubagent,
  defaultOpen = false,
  className,
}: {
  event: AgentMessageEvent
  onOpenSubagent?: (agentId: string) => void
  defaultOpen?: boolean
  className?: string
}) {
  const [open, setOpen] = useState(defaultOpen)
  const isOutbound = event.direction === 'outbound'
  const accentColor = useMemo(
    () => resolveAccentColor(event.color, event.sender_kind),
    [event.color, event.sender_kind],
  )
  const preview = useMemo(
    () => summarizeBody(event.summary, event.text),
    [event.summary, event.text],
  )
  const badgeKind = kindLabel(event.sender_kind)
  const hasBody = Boolean(event.text && event.text.trim().length > 0)
  const canInspect = Boolean(onOpenSubagent && event.has_transcript && event.sender_id)
  const isHighPriority =
    event.priority &&
    ['high', 'urgent', 'message_priority_high'].includes(event.priority.toLowerCase())

  const senderTitle = useMemo(() => {
    const label = (event.sender_label || '').trim()
    const target = (event.target || '').trim()
    if (isOutbound && target) {
      return label ? `${label} → ${target}` : `→ ${target}`
    }
    if (label && target) return `${label} → ${target}`
    return label || (target ? `→ ${target}` : 'Agent 消息')
  }, [event.sender_label, event.target, isOutbound])

  return (
    <div
      data-chat-agent-message=""
      className={cn(
        'min-w-0 overflow-hidden rounded-xl border border-chat-code-border bg-chat-composer-surface/65 transition-colors',
        className,
      )}
    >
      <div className="flex min-h-8.5 min-w-0 items-center gap-1.5 px-2.5 py-1.5">
        <button
          type="button"
          disabled={!hasBody}
          aria-expanded={hasBody ? open : undefined}
          onClick={() => hasBody && setOpen((v) => !v)}
          className={cn(
            'flex min-w-0 flex-1 items-center gap-2 text-left focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring rounded-md',
            hasBody ? 'cursor-pointer' : 'cursor-default',
          )}
        >
          {isOutbound ? (
            <ArrowUpRight
              aria-hidden
              className="size-3.5 shrink-0 text-chat-foreground-faint"
            />
          ) : (
            <ArrowDownLeft
              aria-hidden
              className="size-3.5 shrink-0 text-chat-foreground-faint"
            />
          )}

          <span className="inline-flex shrink-0 items-center gap-1.5">
            <span
              aria-hidden
              className="size-2 shrink-0 rounded-full"
              style={{ backgroundColor: accentColor }}
            />
            <span className="max-w-[180px] truncate text-[12.5px] font-medium text-chat-foreground-strong">
              {senderTitle}
            </span>
          </span>

          {badgeKind && (
            <span className="hidden shrink-0 rounded bg-muted px-1.5 py-0.5 text-[10px] text-chat-foreground-faint sm:inline-block">
              {badgeKind}
            </span>
          )}

          {isHighPriority && (
            <span className="shrink-0 rounded bg-[var(--warn-bg)] px-1.5 py-0.5 text-[10px] font-medium text-[var(--warn)]">
              优先
            </span>
          )}

          {preview && !open && (
            <span className="min-w-0 flex-1 truncate text-[12px] text-chat-foreground-faint">
              {preview}
            </span>
          )}

          {hasBody && (
            <ChevronRight
              aria-hidden
              className={cn(
                'ml-auto size-3.5 shrink-0 text-chat-foreground-faint transition-transform',
                open && 'rotate-90',
              )}
            />
          )}
        </button>

        {canInspect && event.sender_id && (
          <button
            type="button"
            onClick={() => onOpenSubagent?.(event.sender_id!)}
            title={`查看「${event.sender_label || event.sender_id}」独立子会话`}
            aria-label={`查看 ${event.sender_label || event.sender_id} 子会话`}
            className="inline-flex h-6 shrink-0 items-center gap-1 rounded-md border border-border/70 bg-background/70 px-2 text-[11px] font-medium text-chat-foreground transition-colors hover:bg-accent"
          >
            <span>查看子会话</span>
            <ExternalLink className="size-3" />
          </button>
        )}
      </div>

      {open && hasBody && (
        <div className="scrollbar-sleek max-h-96 overflow-y-auto border-t border-chat-code-border/70 bg-background/40 px-3.5 py-2.5">
          <MarkdownMessage content={event.text} className="text-[13px] leading-[1.6]" />
        </div>
      )}
    </div>
  )
}
