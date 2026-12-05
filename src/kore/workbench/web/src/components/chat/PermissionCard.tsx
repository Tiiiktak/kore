import { CheckCircle2, Loader2, ShieldAlert, Terminal } from 'lucide-react'
import type { PermissionOption, PermissionRequestEvent } from '@/lib/chat/events'
import { Button } from '@/components/ui/button'
import { cn } from '@/lib/utils'

const DEFAULT_OPTIONS: PermissionOption[] = [
  { id: 'allow', label: '允许', kind: 'allow' },
  { id: 'deny', label: '拒绝', kind: 'deny' },
]

function isDenyOption(opt: PermissionOption): boolean {
  const k = (opt.kind || opt.id || '').toLowerCase()
  return k.includes('deny') || k.includes('reject') || k.includes('cancel')
}

function isAllowOption(opt: PermissionOption): boolean {
  const k = (opt.kind || opt.id || '').toLowerCase()
  return k.includes('allow') || k.includes('approve') || k.includes('accept')
}

export function PermissionCard({
  event,
  writable,
  submitting = false,
  onRespond,
  onSwitchToTerminal,
  className,
}: {
  event: PermissionRequestEvent
  writable: boolean
  submitting?: boolean
  onRespond: (decision: string, optionId?: string) => void
  onSwitchToTerminal: () => void
  className?: string
}) {
  const options = event.options && event.options.length > 0 ? event.options : DEFAULT_OPTIONS

  return (
    <div
      className={cn(
        'rounded-xl border px-3.5 py-3 transition-colors',
        event.resolved
          ? 'border-chat-code-border bg-chat-code-surface/60'
          : 'border-[var(--warn)]/30 bg-[var(--warn-bg)]/45',
        className,
      )}
    >
      <div className="flex flex-wrap items-center gap-2">
        {event.resolved ? (
          <CheckCircle2 className="size-4 shrink-0 text-[var(--ok)]" />
        ) : (
          <ShieldAlert className="size-4 shrink-0 text-[var(--warn)]" />
        )}
        <span className="text-[13px] font-medium text-chat-foreground-strong">
          {event.resolved ? '权限请求已处理' : '请求确认操作'}
        </span>
        {event.tool_name && (
          <span className="rounded-md border border-chat-inline-code-border bg-chat-inline-code-surface px-1.5 py-0.5 font-mono text-[11px] text-chat-foreground-strong">
            {event.tool_name}
          </span>
        )}
        {event.resolved && event.decision && (
          <span className="ml-auto rounded-full bg-[var(--ok-bg)] px-2 py-0.5 text-[11px] font-medium text-[var(--ok)]">
            {event.decision}
          </span>
        )}
      </div>

      {event.description && (
        <p className="mt-2 text-[13px] leading-relaxed whitespace-pre-wrap break-words text-chat-foreground">
          {event.description}
        </p>
      )}

      {!event.resolved && (
        <div className="mt-3 flex flex-wrap items-center gap-1.5">
          {options.map((opt) => {
            const deny = isDenyOption(opt)
            const allow = isAllowOption(opt)
            return (
              <Button
                key={opt.id}
                type="button"
                size="sm"
                variant={deny ? 'outline' : allow ? 'default' : 'outline'}
                disabled={!writable || submitting}
                onClick={() => onRespond(opt.kind || opt.id, opt.id)}
                className={cn(
                  'h-7.5 rounded-lg px-3 text-xs',
                  allow && 'bg-foreground text-background hover:bg-foreground/90',
                  deny && 'border-destructive/30 text-destructive hover:bg-destructive/10',
                )}
              >
                {submitting && <Loader2 className="mr-1 size-3 animate-spin" />}
                {opt.label}
              </Button>
            )
          })}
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
      )}

      {!event.resolved && !writable && (
        <p className="mt-2 text-[11px] text-chat-foreground-faint">
          当前会话为只读模式，无法直接批准操作。
        </p>
      )}
    </div>
  )
}
