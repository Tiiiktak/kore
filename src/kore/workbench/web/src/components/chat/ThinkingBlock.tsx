import { useState } from 'react'
import { Brain, ChevronDown, ChevronRight, Loader2 } from 'lucide-react'
import { cn } from '@/lib/utils'

function formatLengthHint(text: string): string {
  const len = text.trim().length
  if (len >= 1000) return `${(len / 1000).toFixed(1)}k 字`
  return `${len} 字`
}

export function ThinkingBlock({
  text,
  defaultOpen = false,
  streaming = false,
  className,
}: {
  text: string
  defaultOpen?: boolean
  streaming?: boolean
  className?: string
}) {
  const [override, setOverride] = useState<{ base: boolean; open: boolean } | null>(null)
  const open = override && override.base === defaultOpen ? override.open : defaultOpen

  if (!text.trim() && !streaming) return null

  return (
    <div className={cn('overflow-hidden rounded-lg border border-border bg-muted/40', className)}>
      <button
        type="button"
        onClick={() => setOverride({ base: defaultOpen, open: !open })}
        aria-expanded={open}
        className="text-muted-foreground hover:text-foreground flex w-full items-center gap-2 px-3 py-1.5 text-left text-xs transition-colors"
      >
        {streaming ? (
          <Loader2 className="size-3.5 shrink-0 animate-spin text-[var(--brand)]" />
        ) : (
          <Brain className="size-3.5 shrink-0 text-[var(--brand)]" />
        )}
        <span className="font-medium">{streaming ? '正在思考…' : '思考过程'}</span>
        <span className="text-muted-foreground/80 text-[11px] tabular-nums">
          {formatLengthHint(text)}
        </span>
        <span className="ml-auto shrink-0">
          {open ? <ChevronDown className="size-3.5" /> : <ChevronRight className="size-3.5" />}
        </span>
      </button>
      {open && (
        <div className="border-t border-border/70 px-3 py-2 text-xs leading-relaxed text-muted-foreground whitespace-pre-wrap break-words">
          {text}
        </div>
      )}
    </div>
  )
}
