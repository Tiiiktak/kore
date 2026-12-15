import { useMemo, useState } from 'react'
import {
  Check,
  ChevronRight,
  ClipboardList,
  Copy,
  FileCheck2,
  Loader2,
  MessageSquareText,
} from 'lucide-react'
import type { PermissionOption, PlanReviewEvent } from '@/lib/chat/events'
import { copyText } from '@/lib/clipboard'
import { cn } from '@/lib/utils'
import { Button } from '@/components/ui/button'
import { MarkdownMessage } from './MarkdownMessage'

function shortPlanPath(raw: string): string {
  const parts = raw.split('/').filter(Boolean)
  if (parts.length <= 2) return raw
  return parts.slice(-2).join('/')
}

function statusMeta(status?: string): { label: string; cls: string; isPending: boolean } {
  switch ((status || '').toLowerCase()) {
    case 'pending':
      return {
        label: '待审批',
        cls: 'bg-[var(--warn-bg)] text-[var(--warn)]',
        isPending: true,
      }
    case 'approved':
      return {
        label: '已批准',
        cls: 'bg-[var(--ok-bg)] text-[var(--ok)]',
        isPending: false,
      }
    case 'rejected':
      return {
        label: '继续规划',
        cls: 'bg-muted text-chat-foreground-faint',
        isPending: false,
      }
    default:
      return {
        label: '已生成',
        cls: 'bg-muted text-chat-foreground-faint',
        isPending: false,
      }
  }
}

function pickActionOptions(options?: PermissionOption[]): {
  approveOpt: PermissionOption
  rejectOpt: PermissionOption
} {
  const list = options && options.length > 0 ? options : []
  const approveOpt =
    list.find((o) => {
      const k = (o.kind || o.id || '').toLowerCase()
      return k.includes('allow') || k.includes('approve') || k.includes('accept')
    }) ?? { id: 'accept', label: '批准计划', kind: 'accept' }
  const rejectOpt =
    list.find((o) => {
      const k = (o.kind || o.id || '').toLowerCase()
      return (
        k.includes('deny') ||
        k.includes('decline') ||
        k.includes('reject') ||
        k.includes('revise') ||
        k.includes('cancel')
      )
    }) ?? { id: 'decline', label: '修订计划', kind: 'decline' }
  return { approveOpt, rejectOpt }
}

/**
 * Calm Plan Review / Plan Document card.
 * Expands automatically when awaiting approval (`status === 'pending'`), and stays
 * cleanly collapsible for historical plan documents.
 */
export function PlanReviewCard({
  event,
  writable = false,
  submitting = false,
  onRespond,
  className,
}: {
  event: PlanReviewEvent
  writable?: boolean
  submitting?: boolean
  onRespond?: (requestId: string, decision: string, optionId?: string, feedback?: string) => void
  className?: string
}) {
  const meta = useMemo(() => statusMeta(event.status), [event.status])
  const baseOpen = meta.isPending
  const [override, setOverride] = useState<{ base: boolean; open: boolean } | null>(null)
  const open = override && override.base === baseOpen ? override.open : baseOpen

  const [feedback, setFeedback] = useState('')
  const [copied, setCopied] = useState(false)

  const { approveOpt, rejectOpt } = useMemo(
    () => pickActionOptions(event.options),
    [event.options],
  )

  const hasBody = Boolean(event.plan_text && event.plan_text.trim().length > 0)
  const isExpired = meta.isPending && event.response_capability === 'not_resumable'
  const canInteract = Boolean(
    meta.isPending && !isExpired && onRespond && (event.request_id || event.response_capability === 'message'),
  )
  const isApproved = (event.status || '').toLowerCase() === 'approved'

  const onCopy = async () => {
    if (!event.plan_text) return
    const ok = await copyText(event.plan_text)
    if (ok) {
      setCopied(true)
      setTimeout(() => setCopied(false), 1500)
    }
  }

  return (
    <div
      data-chat-plan-review=""
      className={cn(
        'min-w-0 overflow-hidden rounded-xl border transition-colors',
        meta.isPending
          ? 'border-[var(--warn)]/35 bg-[var(--warn-bg)]/30'
          : 'border-chat-composer-border bg-chat-composer-surface/75',
        className,
      )}
    >
      <div className="flex min-w-0 items-center gap-1.5 px-3.5 py-2.5">
        <button
          type="button"
          disabled={!hasBody}
          aria-expanded={hasBody ? open : undefined}
          onClick={() => hasBody && setOverride({ base: baseOpen, open: !open })}
          className={cn(
            'flex min-w-0 flex-1 items-center gap-2 rounded-md text-left focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring',
            hasBody ? 'cursor-pointer' : 'cursor-default',
          )}
        >
          {isApproved ? (
            <FileCheck2 aria-hidden className="size-4 shrink-0 text-[var(--ok)]" />
          ) : (
            <ClipboardList
              aria-hidden
              className={cn(
                'size-4 shrink-0',
                meta.isPending ? 'text-[var(--warn)]' : 'text-chat-foreground-faint',
              )}
            />
          )}

          <span className="min-w-0 truncate text-[13px] font-semibold text-chat-foreground-strong">
            {event.title?.trim() || '执行计划'}
          </span>

          {event.plan_path && (
            <span
              title={event.plan_path}
              className="hidden max-w-[200px] shrink-0 truncate rounded-md border border-chat-inline-code-border bg-chat-inline-code-surface px-1.5 py-0.5 font-mono text-[10.5px] text-chat-foreground-faint sm:inline-block"
            >
              {shortPlanPath(event.plan_path)}
            </span>
          )}

          <span
            className={cn(
              'ml-auto shrink-0 rounded-full px-2 py-0.5 text-[10.5px] font-medium',
              isExpired ? 'bg-muted text-chat-foreground-faint' : meta.cls,
            )}
          >
            {isExpired ? '已过期' : meta.label}
          </span>

          {hasBody && (
            <ChevronRight
              aria-hidden
              className={cn(
                'size-3.5 shrink-0 text-chat-foreground-faint transition-transform',
                open && 'rotate-90',
              )}
            />
          )}
        </button>

        {hasBody && (
          <button
            type="button"
            onClick={onCopy}
            aria-label="复制计划内容"
            title="复制计划内容"
            className="flex size-6 shrink-0 items-center justify-center rounded-md text-chat-foreground-faint transition-colors hover:bg-accent hover:text-chat-foreground"
          >
            {copied ? <Check className="size-3.5 text-[var(--ok)]" /> : <Copy className="size-3.5" />}
          </button>
        )}
      </div>

      {open && hasBody && (
        <div className="scrollbar-sleek max-h-[420px] overflow-y-auto border-t border-border/60 bg-background/55 px-4 py-3">
          <MarkdownMessage content={event.plan_text} className="text-[13.5px] leading-[1.6]" />
        </div>
      )}

      {event.feedback && (
        <div className="flex items-start gap-1.5 border-t border-border/60 bg-muted/30 px-3.5 py-2 text-[11.5px] text-chat-foreground-faint">
          <MessageSquareText aria-hidden className="mt-0.5 size-3.5 shrink-0" />
          <span className="whitespace-pre-wrap break-words">
            <span className="font-medium text-chat-foreground">审批意见：</span>
            {event.feedback}
          </span>
        </div>
      )}

      {canInteract && (
        <div className="border-t border-border/60 px-3.5 py-2.5">
          <div className="flex flex-col gap-2">
            <input
              type="text"
              value={feedback}
              disabled={!writable || submitting}
              onChange={(e) => setFeedback(e.target.value)}
              placeholder="补充意见或修订建议（可选）…"
              aria-label="计划审批意见"
              className="h-8 w-full rounded-lg border border-chat-composer-border bg-background/80 px-2.5 text-xs text-chat-foreground placeholder:text-chat-foreground-faint outline-none transition-colors focus:border-foreground/30 disabled:opacity-50"
            />
            <div className="flex flex-wrap items-center gap-1.5">
              <Button
                type="button"
                size="sm"
                disabled={!writable || submitting}
                onClick={() =>
                  onRespond?.(
                    event.request_id || '',
                    'accept',
                    approveOpt.id !== 'accept' ? approveOpt.id : undefined,
                    feedback.trim() || undefined,
                  )
                }
                className="h-7.5 rounded-lg bg-foreground px-3 text-xs text-background hover:bg-foreground/90"
              >
                {submitting && <Loader2 className="mr-1 size-3 animate-spin" />}
                {approveOpt.label || '批准计划'}
              </Button>
              <Button
                type="button"
                size="sm"
                variant="outline"
                disabled={!writable || submitting}
                onClick={() =>
                  onRespond?.(
                    event.request_id || '',
                    'decline',
                    rejectOpt.id !== 'decline' ? rejectOpt.id : undefined,
                    feedback.trim() || undefined,
                  )
                }
                className="h-7.5 rounded-lg px-3 text-xs"
              >
                {rejectOpt.label || '修订计划'}
              </Button>
              {!writable ? (
                <span className="ml-auto text-[11px] text-chat-foreground-faint">
                  只读模式无法审批
                </span>
              ) : event.response_capability === 'message' ? (
                <span className="ml-auto text-[11px] text-chat-foreground-faint">
                  将作为后续消息发送
                </span>
              ) : null}
            </div>
          </div>
        </div>
      )}

      {isExpired && (
        <p className="border-t border-border/60 px-3.5 py-2 text-[11px] text-chat-foreground-faint">
          该计划审批已过期（只读），无法直接恢复响应。
        </p>
      )}
    </div>
  )
}
