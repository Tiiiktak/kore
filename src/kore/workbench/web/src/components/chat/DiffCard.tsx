import { useMemo, useState } from 'react'
import { Check, ChevronRight, Copy, ExternalLink, FileMinus2, FilePen, FilePlus2, Sparkles } from 'lucide-react'
import type { FileChangeEvent, StructuredDiffHunk } from '@/lib/chat/events'
import { copyText } from '@/lib/clipboard'
import { cn } from '@/lib/utils'

const MAX_COLLAPSED_LINES = 120

export interface DiffLine {
  kind: 'add' | 'del' | 'meta' | 'header' | 'context'
  text: string
  oldLine?: number | null
  newLine?: number | null
}

const HUNK_HEADER_RE = /^@@\s+-(\d+)(?:,(\d+))?\s+\+(\d+)(?:,(\d+))?\s+@@/

function hunksToDiffLines(hunks: StructuredDiffHunk[]): DiffLine[] {
  const out: DiffLine[] = []
  for (const hunk of hunks) {
    out.push({
      kind: 'header',
      text: `@@ -${hunk.old_start},${hunk.old_lines} +${hunk.new_start},${hunk.new_lines} @@`,
      oldLine: null,
      newLine: null,
    })
    let oldCur = hunk.old_start
    let newCur = hunk.new_start
    for (const line of hunk.lines || []) {
      if (line.startsWith('+')) {
        out.push({ kind: 'add', text: line, oldLine: null, newLine: newCur++ })
      } else if (line.startsWith('-')) {
        out.push({ kind: 'del', text: line, oldLine: oldCur++, newLine: null })
      } else if (line.startsWith('\\')) {
        out.push({ kind: 'meta', text: line, oldLine: null, newLine: null })
      } else {
        out.push({ kind: 'context', text: line, oldLine: oldCur++, newLine: newCur++ })
      }
    }
  }
  return out
}

function parseUnifiedDiff(raw: string): DiffLine[] {
  if (!raw) return []
  const rawLines = raw.split('\n')
  const out: DiffLine[] = []
  let oldCur: number | null = null
  let newCur: number | null = null

  for (const line of rawLines) {
    if (line === '*** Begin Patch' || line === '*** End Patch') {
      continue
    }
    if (
      line.startsWith('*** Update File:') ||
      line.startsWith('*** Add File:') ||
      line.startsWith('*** Delete File:') ||
      line.startsWith('*** Move to:') ||
      line.startsWith('*** End of File')
    ) {
      oldCur = null
      newCur = null
      out.push({ kind: 'meta', text: line, oldLine: null, newLine: null })
      continue
    }
    if (line.startsWith('@@')) {
      const m = HUNK_HEADER_RE.exec(line)
      if (m) {
        oldCur = Number.parseInt(m[1], 10)
        newCur = Number.parseInt(m[3], 10)
      } else {
        oldCur = null
        newCur = null
      }
      out.push({ kind: 'header', text: line, oldLine: null, newLine: null })
      continue
    }
    if (
      line.startsWith('+++') ||
      line.startsWith('---') ||
      line.startsWith('diff ') ||
      line.startsWith('index ') ||
      line.startsWith('\\')
    ) {
      out.push({ kind: 'meta', text: line, oldLine: null, newLine: null })
      continue
    }
    if (line.startsWith('+')) {
      out.push({
        kind: 'add',
        text: line,
        oldLine: null,
        newLine: newCur !== null ? newCur++ : null,
      })
      continue
    }
    if (line.startsWith('-')) {
      out.push({
        kind: 'del',
        text: line,
        oldLine: oldCur !== null ? oldCur++ : null,
        newLine: null,
      })
      continue
    }
    out.push({
      kind: 'context',
      text: line,
      oldLine: oldCur !== null ? oldCur++ : null,
      newLine: newCur !== null ? newCur++ : null,
    })
  }
  return out
}

export function DiffLinesView({
  lines: propLines,
  diff,
  maxCollapsed = MAX_COLLAPSED_LINES,
  className,
}: {
  lines?: DiffLine[]
  diff?: string
  maxCollapsed?: number
  className?: string
}) {
  const [expanded, setExpanded] = useState(false)
  const lines = useMemo(
    () => (propLines && propLines.length > 0 ? propLines : parseUnifiedDiff(diff || '')),
    [propLines, diff],
  )
  const tooLong = lines.length > maxCollapsed
  const visible = tooLong && !expanded ? lines.slice(0, maxCollapsed) : lines

  const hasLineNumbers = useMemo(
    () => lines.some((l) => typeof l.oldLine === 'number' || typeof l.newLine === 'number'),
    [lines],
  )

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
              'flex min-w-full w-max',
              line.kind === 'header' && 'bg-muted/50 py-0.5 text-chat-foreground-faint',
              line.kind === 'meta' && 'text-chat-foreground-faint',
              line.kind === 'add' && 'bg-[var(--diff-added-background)] text-chat-diff-added',
              line.kind === 'del' && 'bg-[var(--diff-removed-background)] text-chat-diff-removed',
              line.kind === 'context' && 'text-chat-foreground',
            )}
          >
            {hasLineNumbers && (
              <span
                aria-hidden
                className="flex shrink-0 select-none border-r border-chat-code-border/60 pr-2 pl-2 text-right text-[11px] tabular-nums text-chat-foreground-faint/65"
              >
                <span className="inline-block w-8">
                  {typeof line.oldLine === 'number' ? line.oldLine : ''}
                </span>
                <span className="ml-1.5 inline-block w-8">
                  {typeof line.newLine === 'number' ? line.newLine : ''}
                </span>
              </span>
            )}
            <span className="px-2.5 whitespace-pre">{line.text || ' '}</span>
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
  hunks: propHunks,
  defaultOpen = false,
  onOpenFile,
  className,
}: {
  event: FileChangeEvent
  hunks?: StructuredDiffHunk[]
  defaultOpen?: boolean
  onOpenFile?: (path: string) => void
  className?: string
}) {
  const [open, setOpen] = useState(defaultOpen)
  const [copied, setCopied] = useState(false)

  const effectiveHunks = propHunks && propHunks.length > 0 ? propHunks : event.hunks

  const parsedLines = useMemo(() => {
    if (effectiveHunks && effectiveHunks.length > 0) {
      return hunksToDiffLines(effectiveHunks)
    }
    return parseUnifiedDiff(event.diff || '')
  }, [effectiveHunks, event.diff])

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
    const rawText = event.diff?.trim()
      ? event.diff
      : parsedLines.map((l) => l.text).join('\n')
    const ok = await copyText(rawText)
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
          {event.is_artifact ? (
            <span className="inline-flex shrink-0 items-center gap-1 rounded bg-violet-500/15 px-1.5 py-0.5 text-[10.5px] font-medium text-violet-400">
              <Sparkles className="size-2.5" />
              产物
            </span>
          ) : (
            <span className="shrink-0 text-chat-foreground-faint transition-colors group-hover/diff:text-chat-foreground">
              {KIND_VERB[kind] ?? KIND_VERB.edit}
            </span>
          )}
          <span
            className="min-w-0 truncate font-mono text-[12.5px] text-chat-foreground transition-colors group-hover/diff:text-chat-foreground-strong"
            title={event.artifact_summary ? `${event.path}\n${event.artifact_summary}` : event.path}
          >
            {shortPathLabel(event.path)}
          </span>
          {(stats.added > 0 || stats.removed > 0) && (
            <span className="shrink-0 font-mono text-[11.5px] tabular-nums">
              {stats.added > 0 && <span className="text-chat-diff-added">+{stats.added}</span>}
              {stats.added > 0 && stats.removed > 0 && (
                <span className="mx-1 text-chat-foreground-faint">/</span>
              )}
              {stats.removed > 0 && (
                <span className="text-chat-diff-removed">-{stats.removed}</span>
              )}
            </span>
          )}
          {onOpenFile && event.path && (
          <button
            type="button"
            onClick={() => onOpenFile(event.path)}
            aria-label={`在右侧打开 ${shortPathLabel(event.path)}`}
            title="在右侧文件浏览器打开"
            className="flex size-6 shrink-0 items-center justify-center rounded-md text-chat-foreground-faint transition-colors hover:bg-accent hover:text-chat-foreground"
          >
            <ExternalLink className="size-3.5" />
          </button>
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

        {onOpenFile && event.path && (
          <button
            type="button"
            onClick={() => onOpenFile(event.path)}
            aria-label={`在右侧打开 ${shortPathLabel(event.path)}`}
            title="在右侧文件浏览器打开"
            className="flex size-6 shrink-0 items-center justify-center rounded-md text-chat-foreground-faint transition-colors hover:bg-accent hover:text-chat-foreground"
          >
            <ExternalLink className="size-3.5" />
          </button>
        )}

        {hasBody && (
          <button
            type="button"
            onClick={onCopy}
            aria-label="复制 Diff"
            title="复制 Diff"
            className="flex size-6 shrink-0 items-center justify-center rounded-md text-chat-foreground-faint transition-colors hover:bg-accent hover:text-chat-foreground"
          >
            {copied ? (
              <Check className="size-3.5 text-[var(--ok)]" />
            ) : (
              <Copy className="size-3.5" />
            )}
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
