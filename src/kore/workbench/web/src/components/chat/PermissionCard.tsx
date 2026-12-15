import { useState } from 'react'
import {
  CheckCircle2,
  ClipboardList,
  Loader2,
  MessageSquareText,
  ShieldAlert,
  Terminal,
} from 'lucide-react'
import type { PermissionOption, PermissionRequestEvent } from '@/lib/chat/events'
import { Button } from '@/components/ui/button'
import { cn } from '@/lib/utils'
import { MarkdownMessage } from './MarkdownMessage'

const DEFAULT_OPTIONS: PermissionOption[] = [
  { id: 'accept', label: '允许', kind: 'accept' },
  { id: 'acceptForSession', label: '本会话允许', kind: 'acceptForSession' },
  { id: 'decline', label: '拒绝', kind: 'decline' },
  { id: 'cancel', label: '取消', kind: 'cancel' },
]

function isDenyOption(opt: PermissionOption): boolean {
  const k = (opt.kind || opt.id || '').toLowerCase()
  return k.includes('deny') || k.includes('decline') || k.includes('reject') || k.includes('cancel')
}

function isPrimaryAllowOption(opt: PermissionOption): boolean {
  const k = (opt.kind || opt.id || '').toLowerCase()
  return k === 'allow' || k === 'accept' || k === 'approve'
}

function isAllowOption(opt: PermissionOption): boolean {
  const k = (opt.kind || opt.id || '').toLowerCase()
  return k.includes('allow') || k.includes('approve') || k.includes('accept')
}

function shortPath(raw: string): string {
  const parts = raw.split('/').filter(Boolean)
  if (parts.length <= 2) return raw
  return parts.slice(-2).join('/')
}

export function PermissionCard({
  event,
  writable,
  supportsFeedback = true,
  submitting = false,
  onRespond,
  onSwitchToTerminal,
  className,
}: {
  event: PermissionRequestEvent
  writable: boolean
  supportsFeedback?: boolean
  submitting?: boolean
  onRespond: (decision: string, optionId?: string, feedback?: string) => void
  onSwitchToTerminal: () => void
  className?: string
}) {
  const [showRejectInput, setShowRejectInput] = useState(false)
  const [rejectReason, setRejectReason] = useState('')

  const options = event.options && event.options.length > 0 ? event.options : DEFAULT_OPTIONS
  const denyOption = options.find(isDenyOption) ?? { id: 'decline', label: '拒绝', kind: 'decline' }
  const isPlan = event.subject === 'plan'
  const isExpired = !event.resolved && event.response_capability === 'not_resumable'
  const isMessageFallback = !event.resolved && event.response_capability === 'message'

  const submitRejectWithFeedback = () => {
    if (!writable || submitting || isExpired) return
    const trimmed = rejectReason.trim()
    onRespond(denyOption.kind || denyOption.id || 'decline', denyOption.id, trimmed || undefined)
    setShowRejectInput(false)
    setRejectReason('')
  }

  return (
    <div
      className={cn(
        'rounded-xl border px-3.5 py-3 transition-colors',
        event.resolved || isExpired
          ? 'border-chat-code-border bg-chat-code-surface/60'
          : 'border-[var(--warn)]/30 bg-[var(--warn-bg)]/45',
        className,
      )}
    >
      <div className="flex flex-wrap items-center gap-2">
        {event.resolved ? (
          <CheckCircle2 className="size-4 shrink-0 text-[var(--ok)]" />
        ) : isPlan ? (
          <ClipboardList className="size-4 shrink-0 text-[var(--warn)]" />
        ) : (
          <ShieldAlert className="size-4 shrink-0 text-[var(--warn)]" />
        )}
        <span className="text-[13px] font-medium text-chat-foreground-strong">
          {isPlan
            ? event.resolved
              ? '计划审批已处理'
              : '请求批准计划'
            : event.resolved
              ? '权限请求已处理'
              : '请求确认操作'}
        </span>
        {event.tool_name && (
          <span className="rounded-md border border-chat-inline-code-border bg-chat-inline-code-surface px-1.5 py-0.5 font-mono text-[11px] text-chat-foreground-strong">
            {event.tool_name}
          </span>
        )}
        {event.plan_path && (
          <span
            title={event.plan_path}
            className="max-w-[220px] truncate rounded-md border border-chat-inline-code-border bg-chat-inline-code-surface px-1.5 py-0.5 font-mono text-[11px] text-chat-foreground-faint"
          >
            {shortPath(event.plan_path)}
          </span>
        )}
        {event.resolved && event.decision && (
          <span className="ml-auto rounded-full bg-[var(--ok-bg)] px-2 py-0.5 text-[11px] font-medium text-[var(--ok)]">
            {event.decision}
          </span>
        )}
        {isExpired && (
          <span className="ml-auto rounded-full bg-muted px-2 py-0.5 text-[11px] font-medium text-chat-foreground-faint">
            已过期
          </span>
        )}
      </div>

      {event.description && (
        <p className="mt-2 text-[13px] leading-relaxed whitespace-pre-wrap break-words text-chat-foreground">
          {event.description}
        </p>
      )}

      {isPlan && event.plan_text && (
        <div className="scrollbar-sleek mt-2.5 max-h-72 overflow-y-auto rounded-lg border border-border/60 bg-background/65 px-3 py-2.5">
          <MarkdownMessage content={event.plan_text} className="text-[13px] leading-[1.6]" />
        </div>
      )}

      {event.resolved && event.feedback && (
        <div className="mt-2 flex items-start gap-1.5 text-[11.5px] text-chat-foreground-faint">
          <MessageSquareText aria-hidden className="mt-0.5 size-3.5 shrink-0" />
          <span className="whitespace-pre-wrap break-words">
            <span className="font-medium text-chat-foreground">说明：</span>
            {event.feedback}
          </span>
        </div>
      )}

      {!event.resolved && !isExpired && (
        <div className="mt-3 flex flex-col gap-2">
          <div className="flex flex-wrap items-center gap-1.5">
            {options.map((opt) => {
              const deny = isDenyOption(opt)
              const primaryAllow = isPrimaryAllowOption(opt)
              const allow = isAllowOption(opt)
              return (
                <Button
                  key={opt.id}
                  type="button"
                  size="sm"
                  variant={deny ? 'outline' : primaryAllow ? 'default' : 'outline'}
                  disabled={!writable || submitting}
                  onClick={() => onRespond(opt.kind || opt.id, opt.id)}
                  className={cn(
                    'h-7.5 rounded-lg px-3 text-xs',
                    primaryAllow && 'bg-foreground text-background hover:bg-foreground/90',
                    !primaryAllow && allow && 'border-foreground/25 text-chat-foreground-strong hover:bg-accent',
                    deny && 'border-destructive/30 text-destructive hover:bg-destructive/10',
                  )}
                >
                  {submitting && <Loader2 className="mr-1 size-3 animate-spin" />}
                  {opt.label}
                </Button>
              )
            })}

            {writable && supportsFeedback && (
              <Button
                type="button"
                size="sm"
                variant="ghost"
                disabled={submitting}
                onClick={() => setShowRejectInput((v) => !v)}
                className="h-7.5 rounded-lg px-2.5 text-xs text-chat-foreground-faint hover:text-chat-foreground"
              >
                拒绝并说明原因
              </Button>
            )}

            <Button
              type="button"
              size="sm"
              variant="ghost"
              onClick={onSwitchToTerminal}
              className="ml-auto h-7.5 gap-1 rounded-lg px-2.5 text-xs text-chat-foreground-faint hover:text-chat-foreground"
            >
              <Terminal className="size-3.5" />
              切到终端
            </Button>
          </div>

          {showRejectInput && writable && supportsFeedback && (
            <div className="flex flex-wrap items-center gap-1.5">
              <input
                type="text"
                value={rejectReason}
                disabled={submitting}
                onChange={(e) => setRejectReason(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' && !e.shiftKey) {
                    e.preventDefault()
                    submitRejectWithFeedback()
                  } else if (e.key === 'Escape') {
                    setShowRejectInput(false)
                  }
                }}
                placeholder="输入拒绝原因或替代指引…"
                aria-label="拒绝原因"
                className="h-7.5 min-w-[200px] flex-1 rounded-lg border border-chat-composer-border bg-background/85 px-2.5 text-xs text-chat-foreground placeholder:text-chat-foreground-faint outline-none transition-colors focus:border-foreground/30 disabled:opacity-50"
              />
              <Button
                type="button"
                size="sm"
                variant="outline"
                disabled={submitting}
                onClick={submitRejectWithFeedback}
                className="h-7.5 rounded-lg border-destructive/30 px-2.5 text-xs text-destructive hover:bg-destructive/10"
              >
                {submitting && <Loader2 className="mr-1 size-3 animate-spin" />}
                确认拒绝
              </Button>
              <Button
                type="button"
                size="sm"
                variant="ghost"
                disabled={submitting}
                onClick={() => {
                  setShowRejectInput(false)
                  setRejectReason('')
                }}
                className="h-7.5 rounded-lg px-2 text-xs text-chat-foreground-faint"
              >
                取消
              </Button>
            </div>
          )}

          {isMessageFallback && writable && (
            <p className="text-[11px] text-chat-foreground-faint">
              当前请求将以文本消息形式发送到会话。
            </p>
          )}
        </div>
      )}

      {isExpired && (
        <p className="mt-2 text-[11px] text-chat-foreground-faint">
          该权限请求已过期（只读），无法直接恢复响应。
        </p>
      )}

      {!event.resolved && !isExpired && !writable && (
        <p className="mt-2 text-[11px] text-chat-foreground-faint">
          当前会话为只读模式，无法直接批准操作。
        </p>
      )}
    </div>
  )
}
