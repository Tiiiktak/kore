import { useMemo, useState } from 'react'
import { Check, ChevronRight, Copy, FileMinus2, FilePen, FilePlus2 } from 'lucide-react'
import type { FileChangeEvent } from '@/lib/chat/events'
import { copyText } from '@/lib/clipboard'
import { cn } from '@/lib/utils'

const MAX_COLLAPSED_LINES = 120

export interface DiffLine {
  kind: 'add' | 'del' | 'meta' | 'header' | 'context'
  text: string
}

export function parseUnifiedDiff(raw: string): DiffLine[] {
  if (!raw) return []
  return raw.split('\n').map((line) => {
    if (line.startsWith('@@')) return { kind: 'header', text: line }
    if (line.startsWith('+++') || line.startsWith('---') || line.startsWith('diff ')) {
      return { kind: 'meta', text: line }
    }
    if (line.startsWith('+')) return { kind: 'add', text: line }
    if (line.startsWith('-')) return { kind: 'del', text: line }
    return { kind: 'context', text: line }
  })
}

export function DiffLinesView({
  lines,
  maxCollapsed = MAX_COLLAPSED_LINES,
  className,
}: {
  lines: DiffLine[]
  maxCollapsed?: number
  className?: string
}) {
  const [expanded, setExpanded] = useState(false)
  const tooLong = lines.length > maxCollapsed
  const visible = tooLong && !expanded ? lines.slice(0, maxCollapsed) : lines

  return (
    <div
      className={cn(
        'overflow-hidden rounded-lg border border-chat-code-border bg-chat-code-surface',
        className,
      )}
    >
      <div className="scrollbar-sleek max-h-80 overflow-auto py-1 font-mono text-[12px] leading-[1.55]">
        {visible.map((line, idx) => (
          <div
            key={idx}
            className={cn(
              'min-w-max px-2.5 whitespace-pre',
              line.kind === 'header' && 'bg-muted/50 py-0.5 text-chat-foreground-faint',
              line.kind === 'meta' && 'text-chat-foreground-faint',
              line.kind === 'add' && 'bg-[var(--diff-added-background)] text-chat-diff-added',
              line.kind === 'del' && 'bg-[var(--diff-removed-background)] text-chat-diff-removed',
              line.kind === 'context' && 'text-chat-foreground',
            )}
          >
            {line.text || ' '}
          </div>
        ))}
      </div>
      {tooLong && (
        <div className="border-t border-chat-code-border px-3 py-1.5 text-center">
          <button
            type="button"
            onClick={() => setExpanded((v) => !v)}
            className="text-[11px] text-chat-foreground-faint transition-colors hover:text-chat-foreground"
          >
            {expanded ? '收起部分行' : `展开剩余 ${lines.length - maxCollapsed} 行`}
          </button>
        </div>
      )}
    </div>
  )
}

function KindIcon({ kind }: { kind: 'create' | 'edit' | 'delete' }) {
  const cls = 'size-3.5 shrink-0 text-chat-foreground-faint'
  if (kind === 'create') return <FilePlus2 className={cls} />
  if (kind === 'delete') return <FileMinus2 className={cls} />
  return <FilePen className={cls} />
}

const KIND_VERB: Record<'create' | 'edit' | 'delete', string> = {
  create: '新建',
  edit: '编辑',
  delete: '删除',
}

function shortPathLabel(path: string): string {
  const parts = path.split('/').filter(Boolean)
  if (parts.length <= 2) return path
  return parts.slice(-2).join('/')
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
  const [copied, setCopied] = useState(false)

  const parsedLines = useMemo(() => parseUnifiedDiff(event.diff || ''), [event.diff])
  const stats = useMemo(() => {
    let added = 0
    let removed = 0
    for (const line of parsedLines) {
      if (line.kind === 'add') added++
      else if (line.kind === 'del') removed++
    }
    return { added, removed }
  }, [parsedLines])

  const kind = event.kind ?? 'edit'
  const hasBody = parsedLines.length > 0

  const onCopy = async () => {
    const ok = await copyText(event.diff || '')
    if (ok) {
      setCopied(true)
      setTimeout(() => setCopied(false), 1500)
    }
  }

  return (
    <div className={cn('min-w-0', className)}>
      <div className="flex min-w-0 items-center gap-1.5">
        <button
          type="button"
          onClick={() => hasBody && setOpen((v) => !v)}
          aria-expanded={hasBody ? open : undefined}
          className={cn(
            'group/diff flex min-h-6.5 min-w-0 flex-1 items-center gap-2 rounded-md py-0.5 text-left text-[13px] transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring',
            hasBody ? 'cursor-pointer' : 'cursor-default',
          )}
        >
          <KindIcon kind={kind} />
          <span className="shrink-0 text-chat-foreground-faint transition-colors group-hover/diff:text-chat-foreground">
            {KIND_VERB[kind] ?? KIND_VERB.edit}
          </span>
          <span
            className="min-w-0 truncate font-mono text-[12.5px] text-chat-foreground transition-colors group-hover/diff:text-chat-foreground-strong"
            title={event.path}
          >
            {shortPathLabel(event.path)}
          </span>
          {(stats.added > 0 || stats.removed > 0) && (
            <span className="shrink-0 font-mono text-[11.5px] tabular-nums">
              {stats.added > 0 && <span className="text-chat-diff-added">+{stats.added}</span>}
              {stats.added > 0 && stats.removed > 0 && <span className="mx-1 text-chat-foreground-faint">/</span>}
              {stats.removed > 0 && <span className="text-chat-diff-removed">-{stats.removed}</span>}
            </span>
          )}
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
            aria-label="复制 Diff"
            title="复制 Diff"
            className="flex size-6 shrink-0 items-center justify-center rounded-md text-chat-foreground-faint transition-colors hover:bg-accent hover:text-chat-foreground"
          >
            {copied ? <Check className="size-3.5 text-[var(--ok)]" /> : <Copy className="size-3.5" />}
          </button>
        )}
      </div>

      {open && hasBody && (
        <div className="mt-1.5">
          <DiffLinesView lines={parsedLines} />
        </div>
      )}
    </div>
  )
}
