// REX-38: Terminal incremental search bar (⌘F) backed by @xterm/addon-search.
import { useEffect, useRef, useState } from 'react'
import { ChevronDown, ChevronUp, Regex, CaseSensitive, WholeWord, X } from 'lucide-react'
import type { ISearchOptions } from '@xterm/addon-search'
import { cn } from '@/lib/utils'

export interface TerminalSearchBarProps {
  open: boolean
  matchIndex: number
  matchCount: number
  onFindNext: (query: string, opts: ISearchOptions) => void
  onFindPrev: (query: string, opts: ISearchOptions) => void
  onClear: () => void
  onClose: () => void
}

export function TerminalSearchBar({
  open,
  matchIndex,
  matchCount,
  onFindNext,
  onFindPrev,
  onClear,
  onClose,
}: TerminalSearchBarProps) {
  const inputRef = useRef<HTMLInputElement>(null)
  const [query, setQuery] = useState('')
  const [caseSensitive, setCaseSensitive] = useState(false)
  const [regex, setRegex] = useState(false)
  const [wholeWord, setWholeWord] = useState(false)

  useEffect(() => {
    if (open) {
      requestAnimationFrame(() => {
        inputRef.current?.focus()
        inputRef.current?.select()
      })
    } else {
      onClear()
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open])

  useEffect(() => {
    if (!open) return
    if (!query) {
      onClear()
      return
    }
    onFindNext(query, { caseSensitive, regex, wholeWord, incremental: true })
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [query, caseSensitive, regex, wholeWord, open])

  if (!open) return null

  const opts: ISearchOptions = { caseSensitive, regex, wholeWord }
  const countLabel =
    !query
      ? ''
      : matchCount > 0
        ? `${matchIndex >= 0 ? matchIndex + 1 : 1}/${matchCount}`
        : '0/0'

  return (
    <div
      role="search"
      aria-label="终端搜索"
      onKeyDown={(e) => {
        if (e.key === 'Escape') {
          e.preventDefault()
          e.stopPropagation()
          onClose()
        }
      }}
      className="bg-popover/95 text-popover-foreground border-border/80 dark:border-white/[0.12] absolute top-2 right-2 left-2 z-[7] flex max-w-[calc(100%-16px)] items-center gap-0.5 rounded-[14px] border px-2 py-1 shadow-lg backdrop-blur-md sm:right-3 sm:left-auto sm:w-[min(430px,calc(100%-24px))] sm:gap-1"
    >
      <input
        ref={inputRef}
        type="text"
        value={query}
        aria-label="搜索终端输出"
        onChange={(e) => setQuery(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === 'Enter') {
            e.preventDefault()
            e.stopPropagation()
            if (e.shiftKey) onFindPrev(query, opts)
            else onFindNext(query, opts)
          }
        }}
        placeholder="搜索终端输出…"
        className="text-foreground placeholder:text-muted-foreground focus-visible:ring-ring h-8 min-w-0 flex-1 rounded-md bg-transparent px-1.5 font-mono text-[12px] outline-none focus-visible:ring-2"
      />
      {countLabel && (
        <span
          aria-live="polite"
          className={cn(
            'min-w-[30px] shrink-0 text-right font-mono text-[11px] tabular-nums',
            matchCount === 0 ? 'text-rose-600 dark:text-rose-400' : 'text-muted-foreground',
          )}
        >
          {countLabel}
        </span>
      )}
      <div className="bg-border mx-0.5 h-4 w-px shrink-0" />
      <button
        type="button"
        onClick={() => setCaseSensitive((v) => !v)}
        aria-pressed={caseSensitive}
        aria-label="区分大小写"
        title="区分大小写"
        className={cn(
          'focus-visible:ring-ring flex min-h-[34px] min-w-[30px] shrink-0 items-center justify-center rounded-full transition-colors focus-visible:ring-2 focus-visible:outline-none sm:size-7 sm:min-h-0 sm:min-w-0',
          caseSensitive
            ? 'bg-foreground text-background'
            : 'text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground',
        )}
      >
        <CaseSensitive className="size-3.5" />
      </button>
      <button
        type="button"
        onClick={() => setWholeWord((v) => !v)}
        aria-pressed={wholeWord}
        aria-label="全词匹配"
        title="全词匹配"
        className={cn(
          'focus-visible:ring-ring flex min-h-[34px] min-w-[30px] shrink-0 items-center justify-center rounded-full transition-colors focus-visible:ring-2 focus-visible:outline-none sm:size-7 sm:min-h-0 sm:min-w-0',
          wholeWord
            ? 'bg-foreground text-background'
            : 'text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground',
        )}
      >
        <WholeWord className="size-3.5" />
      </button>
      <button
        type="button"
        onClick={() => setRegex((v) => !v)}
        aria-pressed={regex}
        aria-label="正则表达式"
        title="正则表达式"
        className={cn(
          'focus-visible:ring-ring flex min-h-[34px] min-w-[30px] shrink-0 items-center justify-center rounded-full transition-colors focus-visible:ring-2 focus-visible:outline-none sm:size-7 sm:min-h-0 sm:min-w-0',
          regex
            ? 'bg-foreground text-background'
            : 'text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground',
        )}
      >
        <Regex className="size-3.5" />
      </button>
      <div className="bg-border mx-0.5 h-4 w-px shrink-0" />
      <button
        type="button"
        onClick={() => query && onFindPrev(query, opts)}
        disabled={!query}
        aria-label="上一个匹配"
        title="上一个 (Shift+Enter)"
        className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground focus-visible:ring-ring flex min-h-[34px] min-w-[30px] shrink-0 items-center justify-center rounded-full transition-colors focus-visible:ring-2 focus-visible:outline-none disabled:opacity-35 sm:size-7 sm:min-h-0 sm:min-w-0"
      >
        <ChevronUp className="size-3.5" />
      </button>
      <button
        type="button"
        onClick={() => query && onFindNext(query, opts)}
        disabled={!query}
        aria-label="下一个匹配"
        title="下一个 (Enter)"
        className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground focus-visible:ring-ring flex min-h-[34px] min-w-[30px] shrink-0 items-center justify-center rounded-full transition-colors focus-visible:ring-2 focus-visible:outline-none disabled:opacity-35 sm:size-7 sm:min-h-0 sm:min-w-0"
      >
        <ChevronDown className="size-3.5" />
      </button>
      <button
        type="button"
        onClick={onClose}
        aria-label="关闭搜索"
        title="关闭 (Esc)"
        className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground focus-visible:ring-ring flex min-h-[34px] min-w-[30px] shrink-0 items-center justify-center rounded-full transition-colors focus-visible:ring-2 focus-visible:outline-none sm:size-7 sm:min-h-0 sm:min-w-0"
      >
        <X className="size-3.5" />
      </button>
    </div>
  )
}
