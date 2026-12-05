import { useMemo, useState } from 'react'
import { Check, ChevronDown, ChevronRight, Copy, FileDiff } from 'lucide-react'
import type { FileChangeEvent } from '@/lib/chat/events'
import { copyText } from '@/lib/clipboard'
import { cn } from '@/lib/utils'

const MAX_COLLAPSED_LINES = 120

const KIND_META: Record<'create' | 'edit' | 'delete', { label: string; cls: string }> = {
  create: { label: '新建', cls: 'bg-[var(--ok-bg)] text-[var(--ok)]' },
  edit: { label: '修改', cls: 'bg-[var(--info-bg)] text-[var(--info)]' },
  delete: { label: '删除', cls: 'bg-[var(--bad-bg)] text-[var(--bad)]' },
}

export function DiffCard({
  event,
  defaultOpen = true,
  className,
}: {
  event: FileChangeEvent
  defaultOpen?: boolean
  className?: string
}) {
  const [open, setOpen] = useState(defaultOpen)
  const [expanded, setExpanded] = useState(false)
  const [copied, setCopied] = useState(false)

  const lines = useMemo(() => (event.diff ? event.diff.split('\n') : []), [event.diff])
  const stats = useMemo(() => {
    let added = 0
    let removed = 0
    for (const line of lines) {
      if (line.startsWith('+++') || line.startsWith('---')) continue
      if (line.startsWith('+')) added++
      else if (line.startsWith('-')) removed++
    }
    return { added, removed }
  }, [lines])

  const kind = event.kind ?? 'edit'
  const kindInfo = KIND_META[kind] ?? KIND_META.edit
  const tooLong = lines.length > MAX_COLLAPSED_LINES
  const visibleLines = tooLong && !expanded ? lines.slice(0, MAX_COLLAPSED_LINES) : lines

  const onCopy = async () => {
    const ok = await copyText(event.diff || '')
    if (ok) {
      setCopied(true)
      setTimeout(() => setCopied(false), 1500)
    }
  }

  return (
    <div className={cn('overflow-hidden rounded-lg border border-border bg-card', className)}>
      <div className="flex items-center gap-2 px-3 py-2">
        <button
          type="button"
          onClick={() => setOpen((v) => !v)}
          aria-expanded={open}
          className="flex min-w-0 flex-1 items-center gap-2 text-left"
        >
          <FileDiff className="text-muted-foreground size-3.5 shrink-0" />
          <span className={cn('shrink-0 rounded px-1.5 py-0.5 text-[10.5px] font-medium', kindInfo.cls)}>
            {kindInfo.label}
          </span>
          <span className="text-foreground min-w-0 flex-1 truncate font-mono text-[12px]" title={event.path}>
            {event.path}
          </span>
          {(stats.added > 0 || stats.removed > 0) && (
            <span className="shrink-0 font-mono text-[11px] tabular-nums">
              {stats.added > 0 && <span className="text-[var(--ok)]">+{stats.added}</span>}
              {stats.added > 0 && stats.removed > 0 && <span className="text-muted-foreground"> / </span>}
              {stats.removed > 0 && <span className="text-[var(--bad)]">-{stats.removed}</span>}
            </span>
          )}
        </button>
        <button
          type="button"
          onClick={onCopy}
          aria-label="复制 Diff"
          className="text-muted-foreground hover:bg-muted hover:text-foreground inline-flex shrink-0 items-center gap-1 rounded px-1.5 py-0.5 text-[11px] transition-colors"
        >
          {copied ? <Check className="size-3 text-[var(--ok)]" /> : <Copy className="size-3" />}
        </button>
        <button
          type="button"
          onClick={() => setOpen((v) => !v)}
          aria-label={open ? '折叠 Diff' : '展开 Diff'}
          className="text-muted-foreground hover:text-foreground shrink-0"
        >
          {open ? <ChevronDown className="size-3.5" /> : <ChevronRight className="size-3.5" />}
        </button>
      </div>

      {open && (
        <div className="border-t border-border bg-[var(--term-bg)]">
          <div className="overflow-x-auto py-1.5 font-mono text-[12px] leading-[1.55]">
            {visibleLines.map((line, idx) => {
              const isHeader = line.startsWith('@@')
              const isMeta = line.startsWith('+++') || line.startsWith('---') || line.startsWith('diff ')
              const isAdd = !isMeta && line.startsWith('+')
              const isDel = !isMeta && line.startsWith('-')
              return (
                <div
                  key={idx}
                  className={cn(
                    'min-w-max px-3 whitespace-pre',
                    isHeader && 'bg-[#58a6ff]/15 text-[#79c0ff]',
                    isMeta && 'text-[#8b949e]',
                    isAdd && 'bg-[#2ea043]/20 text-[#aff5b4]',
                    isDel && 'bg-[#f85149]/20 text-[#ffdcd7]',
                    !isHeader && !isMeta && !isAdd && !isDel && 'text-[#d0d7de]',
                  )}
                >
                  {line || ' '}
                </div>
              )
            })}
          </div>
          {tooLong && (
            <div className="border-t border-white/10 px-3 py-1.5 text-center">
              <button
                type="button"
                onClick={() => setExpanded((v) => !v)}
                className="text-[11px] text-[#79c0ff] hover:underline"
              >
                {expanded ? '收起部分行' : `展开剩余 ${lines.length - MAX_COLLAPSED_LINES} 行`}
              </button>
            </div>
          )}
        </div>
      )}
    </div>
  )
}
