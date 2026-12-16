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
      className="absolute top-2 right-3 z-[7] flex items-center gap-1 rounded-[14px] border border-white/[0.1] bg-[#16161a]/95 px-2 py-1 text-zinc-100 shadow-lg backdrop-blur-md"
    >
      <input
        ref={inputRef}
        type="text"
        value={query}
        onChange={(e) => setQuery(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === 'Escape') {
            e.preventDefault()
            e.stopPropagation()
            onClose()
          } else if (e.key === 'Enter') {
            e.preventDefault()
            e.stopPropagation()
            if (e.shiftKey) onFindPrev(query, opts)
            else onFindNext(query, opts)
          }
        }}
        placeholder="搜索终端输出…"
        className="h-7 w-44 bg-transparent px-1.5 font-mono text-[12px] text-zinc-100 placeholder:text-zinc-500 outline-none sm:w-56"
      />
      {countLabel && (
        <span
          className={cn(
            'min-w-[34px] text-right font-mono text-[11px] tabular-nums',
            matchCount === 0 ? 'text-rose-400' : 'text-zinc-400',
          )}
        >
          {countLabel}
        </span>
      )}
      <div className="mx-0.5 h-4 w-px bg-white/[0.08]" />
      <button
        type="button"
        onClick={() => setCaseSensitive((v) => !v)}
        aria-pressed={caseSensitive}
        title="区分大小写"
        className={cn(
          'flex size-6 items-center justify-center rounded-full transition-colors',
          caseSensitive
            ? 'bg-white text-zinc-950'
            : 'text-zinc-400 hover:bg-white/[0.08] hover:text-zinc-100',
        )}
      >
        <CaseSensitive className="size-3.5" />
      </button>
      <button
        type="button"
        onClick={() => setWholeWord((v) => !v)}
        aria-pressed={wholeWord}
        title="全词匹配"
        className={cn(
          'flex size-6 items-center justify-center rounded-full transition-colors',
          wholeWord
            ? 'bg-white text-zinc-950'
            : 'text-zinc-400 hover:bg-white/[0.08] hover:text-zinc-100',
        )}
      >
        <WholeWord className="size-3.5" />
      </button>
      <button
        type="button"
        onClick={() => setRegex((v) => !v)}
        aria-pressed={regex}
        title="正则表达式"
        className={cn(
          'flex size-6 items-center justify-center rounded-full transition-colors',
          regex
            ? 'bg-white text-zinc-950'
            : 'text-zinc-400 hover:bg-white/[0.08] hover:text-zinc-100',
        )}
      >
        <Regex className="size-3.5" />
      </button>
      <div className="mx-0.5 h-4 w-px bg-white/[0.08]" />
      <button
        type="button"
        onClick={() => query && onFindPrev(query, opts)}
        disabled={!query}
        aria-label="上一个匹配"
        title="上一个 (Shift+Enter)"
        className="flex size-6 items-center justify-center rounded-full text-zinc-300 transition-colors hover:bg-white/[0.08] hover:text-white disabled:opacity-35"
      >
        <ChevronUp className="size-3.5" />
      </button>
      <button
        type="button"
        onClick={() => query && onFindNext(query, opts)}
        disabled={!query}
        aria-label="下一个匹配"
        title="下一个 (Enter)"
        className="flex size-6 items-center justify-center rounded-full text-zinc-300 transition-colors hover:bg-white/[0.08] hover:text-white disabled:opacity-35"
      >
        <ChevronDown className="size-3.5" />
      </button>
      <button
        type="button"
        onClick={onClose}
        aria-label="关闭搜索"
        title="关闭 (Esc)"
        className="flex size-6 items-center justify-center rounded-full text-zinc-400 transition-colors hover:bg-white/[0.08] hover:text-white"
      >
        <X className="size-3.5" />
      </button>
    </div>
  )
}
