import { useState } from 'react'
import { ChevronRight } from 'lucide-react'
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
    <div className={cn('min-w-0', className)}>
      <button
        type="button"
        onClick={() => setOverride({ base: defaultOpen, open: !open })}
        aria-expanded={open}
        data-state={open ? 'open' : 'closed'}
        className="group/reasoning inline-flex max-w-full items-center gap-1.5 rounded-md py-0.5 text-left text-xs text-chat-foreground-faint transition-colors hover:text-chat-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
      >
        {streaming ? (
          <span className="shimmer font-medium text-chat-foreground">正在思考…</span>
        ) : (
          <span className="truncate">
            思考过程
            {text.trim().length > 0 && (
              <span className="ml-1 tabular-nums opacity-75">· {formatLengthHint(text)}</span>
            )}
          </span>
        )}
        <ChevronRight
          aria-hidden
          className={cn(
            'size-3.5 shrink-0 text-chat-foreground-faint transition-all',
            'opacity-0 group-hover/reasoning:opacity-100 group-focus-visible/reasoning:opacity-100 touch:opacity-100',
            open && 'rotate-90 opacity-100',
          )}
        />
      </button>

      {open && text.trim().length > 0 && (
        <div className="scrollbar-sleek ml-2 mt-1 max-h-72 overflow-y-auto border-l border-border/50 py-1 pl-3 text-xs leading-relaxed whitespace-pre-wrap break-words text-chat-foreground-faint">
          {text}
        </div>
      )}
    </div>
  )
}
