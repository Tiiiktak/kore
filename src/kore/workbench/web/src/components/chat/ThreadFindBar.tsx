import { useEffect, useRef } from 'react'
import { ChevronDown, ChevronUp, Search, X } from 'lucide-react'
import { cn } from '@/lib/utils'

export interface ThreadFindBarProps {
  open: boolean
  query: string
  matchCount: number
  activeIndex: number
  onQueryChange: (q: string) => void
  onPrev: () => void
  onNext: () => void
  onClose: () => void
}

export function ThreadFindBar({
  open,
  query,
  matchCount,
  activeIndex,
  onQueryChange,
  onPrev,
  onNext,
  onClose,
}: ThreadFindBarProps) {
  const inputRef = useRef<HTMLInputElement>(null)

  useEffect(() => {
    if (!open) return
    requestAnimationFrame(() => {
      inputRef.current?.focus()
      inputRef.current?.select()
    })
  }, [open])

  if (!open) return null

  const hasQuery = query.trim().length > 0
  const noMatches = hasQuery && matchCount === 0

  return (
    <div
      role="search"
      aria-label="在对话中搜索"
      className="pointer-events-auto absolute top-11 right-4 z-30 flex w-[min(320px,calc(100%-2rem))] items-center gap-1 rounded-full border border-border/80 bg-popover/96 py-1 pr-1.5 pl-3 shadow-[0_12px_32px_-12px_rgba(0,0,0,0.45)] backdrop-blur-md sm:right-6 dark:border-white/[0.11]"
    >
      <Search className="size-3.5 shrink-0 text-muted-foreground" />
      <input
        ref={inputRef}
        value={query}
        onChange={(e) => onQueryChange(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === 'Escape') {
            e.preventDefault()
            onClose()
          } else if (e.key === 'Enter') {
            e.preventDefault()
            if (e.shiftKey) onPrev()
            else onNext()
          }
        }}
        placeholder="搜索本会话内容…"
        className="h-6 min-w-0 flex-1 bg-transparent text-xs text-foreground placeholder:text-muted-foreground/75 outline-none"
      />
      {hasQuery && (
        <span
          className={cn(
            'shrink-0 px-1 font-mono text-[10.5px] tabular-nums',
            noMatches ? 'text-[var(--warn)]' : 'text-muted-foreground',
          )}
        >
          {matchCount > 0 ? `${activeIndex + 1}/${matchCount}` : '0/0'}
        </span>
      )}
      <button
        type="button"
        disabled={matchCount === 0}
        onClick={onPrev}
        aria-label="上一个匹配"
        className="flex size-6 shrink-0 items-center justify-center rounded-full text-muted-foreground transition-colors hover:bg-accent hover:text-foreground disabled:opacity-30"
      >
        <ChevronUp className="size-3.5" />
      </button>
      <button
        type="button"
        disabled={matchCount === 0}
        onClick={onNext}
        aria-label="下一个匹配"
        className="flex size-6 shrink-0 items-center justify-center rounded-full text-muted-foreground transition-colors hover:bg-accent hover:text-foreground disabled:opacity-30"
      >
        <ChevronDown className="size-3.5" />
      </button>
      <button
        type="button"
        onClick={onClose}
        aria-label="关闭搜索"
        className="flex size-6 shrink-0 items-center justify-center rounded-full text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
      >
        <X className="size-3.5" />
      </button>
    </div>
  )
}
