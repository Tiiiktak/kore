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
        'rounded-xl border border-border p-3.5 transition-colors',
        event.resolved ? 'bg-card' : 'bg-[var(--warn-bg)]/55',
        className,
      )}
    >
      <div className="flex flex-wrap items-center gap-2">
        {event.resolved ? (
          <CheckCircle2 className="size-4 shrink-0 text-[var(--ok)]" />
        ) : (
          <ShieldAlert className="size-4 shrink-0 text-[var(--warn)]" />
        )}
        <span className="text-foreground text-[13px] font-semibold">
          {event.resolved ? '权限请求已处理' : 'Agent 请求确认操作'}
        </span>
        {event.tool_name && (
          <span className="bg-background/80 text-foreground rounded border border-border px-1.5 py-0.5 font-mono text-[11px]">
            {event.tool_name}
          </span>
        )}
        {event.resolved && event.decision && (
          <span className="bg-[var(--ok-bg)] text-[var(--ok)] ml-auto rounded-full px-2 py-0.5 text-[11px] font-medium">
            {event.decision}
          </span>
        )}
      </div>

      {event.description && (
        <p className="text-foreground/90 mt-2 text-[13px] leading-relaxed whitespace-pre-wrap break-words">
          {event.description}
        </p>
      )}

      {!event.resolved && (
        <div className="mt-3 flex flex-wrap items-center gap-2">
          {options.map((opt) => {
            const deny = isDenyOption(opt)
            const allow = isAllowOption(opt)
            return (
              <Button
                key={opt.id}
                type="button"
                size="sm"
                variant={deny ? 'destructive' : allow ? 'default' : 'outline'}
                disabled={!writable || submitting}
                onClick={() => onRespond(opt.kind || opt.id, opt.id)}
                className={cn(
                  'h-8 text-xs',
                  allow && 'bg-[var(--claude)] text-white hover:bg-[var(--claude)]/90',
                )}
              >
                {submitting && <Loader2 className="mr-1 size-3.5 animate-spin" />}
                {opt.label}
              </Button>
            )
          })}
          <Button
            type="button"
            size="sm"
            variant="outline"
            onClick={onSwitchToTerminal}
            className="ml-auto h-8 gap-1 text-xs"
          >
            <Terminal className="size-3.5" />
            切到终端
          </Button>
        </div>
      )}

      {!event.resolved && !writable && (
        <p className="text-muted-foreground mt-2 text-[11px]">
          当前会话为只读模式，无法直接批准操作。
        </p>
      )}
    </div>
  )
}
