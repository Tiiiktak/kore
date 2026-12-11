import { useMemo, useState } from 'react'
import { ChevronRight, ExternalLink, FileDiff, FileMinus2, FilePen, FilePlus2 } from 'lucide-react'
import type { FileChangeEvent, StructuredDiffHunk } from '@/lib/chat/events'
import { cn } from '@/lib/utils'
import { DiffLinesView, type DiffLine } from './DiffCard'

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

function eventToDiffLines(event: FileChangeEvent): DiffLine[] {
  if (event.hunks && event.hunks.length > 0) {
    return hunksToDiffLines(event.hunks)
  }
  return parseUnifiedDiff(event.diff || '')
}

function splitFilePath(rawPath: string): { basename: string; dir: string } {
  const normalized = rawPath.replace(/\/+$/, '')
  const idx = normalized.lastIndexOf('/')
  if (idx < 0) return { basename: normalized || rawPath, dir: '' }
  return {
    basename: normalized.slice(idx + 1) || normalized,
    dir: normalized.slice(0, idx),
  }
}

interface AggregatedFile {
  path: string
  basename: string
  dir: string
  kind: 'create' | 'edit' | 'delete'
  added: number
  removed: number
  editCount: number
  latestLines: DiffLine[]
}

function KindIcon({ kind }: { kind: 'create' | 'edit' | 'delete' }) {
  const cls = 'size-3.5 shrink-0 text-chat-foreground-faint'
  if (kind === 'create') return <FilePlus2 aria-hidden className={cls} />
  if (kind === 'delete') return <FileMinus2 aria-hidden className={cls} />
  return <FilePen aria-hidden className={cls} />
}

export interface TurnDiffRollupProps {
  changes: FileChangeEvent[]
  defaultOpen?: boolean
  onOpenFile?: (path: string) => void
  className?: string
}

/**
 * Per-turn aggregated file-change rollup shown at the bottom of assistant turns
 * that touch multiple file changes. Deduplicates repeated edits to the same path,
 * sums +additions / -deletions across hunks/diffs, and expands inline diffs on click.
 */
export function TurnDiffRollup({
  changes,
  defaultOpen = false,
  onOpenFile,
  className,
}: TurnDiffRollupProps) {
  const [open, setOpen] = useState(defaultOpen)
  const [expandedPaths, setExpandedPaths] = useState<Record<string, boolean>>({})

  const { files, totalAdded, totalRemoved } = useMemo(() => {
    const byPath = new Map<string, AggregatedFile>()
    let sumAdded = 0
    let sumRemoved = 0

    for (const ev of changes) {
      const path = (ev.path || '').trim()
      if (!path) continue

      const lines = eventToDiffLines(ev)
      let added = 0
      let removed = 0
      for (const line of lines) {
        if (line.kind === 'add') added++
        else if (line.kind === 'del') removed++
      }
      sumAdded += added
      sumRemoved += removed

      const kind: 'create' | 'edit' | 'delete' = ev.kind ?? 'edit'
      const existing = byPath.get(path)
      if (existing) {
        existing.added += added
        existing.removed += removed
        existing.editCount += 1
        if (kind === 'delete') {
          existing.kind = 'delete'
        } else if (existing.kind !== 'create') {
          existing.kind = kind
        }
        if (lines.length > 0) {
          existing.latestLines = lines
        }
      } else {
        const { basename, dir } = splitFilePath(path)
        byPath.set(path, {
          path,
          basename,
          dir,
          kind,
          added,
          removed,
          editCount: 1,
          latestLines: lines,
        })
      }
    }

    return {
      files: Array.from(byPath.values()),
      totalAdded: sumAdded,
      totalRemoved: sumRemoved,
    }
  }, [changes])

  if (changes.length < 2 || files.length === 0) return null

  const toggleFile = (path: string) => {
    setExpandedPaths((prev) => ({ ...prev, [path]: !prev[path] }))
  }

  return (
    <div
      data-chat-turn-diff-rollup=""
      className={cn(
        'min-w-0 overflow-hidden rounded-2xl border border-chat-code-border bg-chat-composer-surface/75 transition-colors',
        className,
      )}
    >
      <button
        type="button"
        aria-expanded={open}
        onClick={() => setOpen((v) => !v)}
        className="flex min-h-10 w-full cursor-pointer items-center gap-2 px-3.5 py-2 text-left text-xs transition-colors hover:bg-accent/40 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
      >
        <FileDiff aria-hidden className="size-3.5 shrink-0 text-chat-foreground-faint" />
        <span className="font-medium text-chat-foreground-strong">
          本轮改动 {files.length} 个文件
        </span>
        {(totalAdded > 0 || totalRemoved > 0) && (
          <span className="shrink-0 font-mono text-[11.5px] tabular-nums">
            {totalAdded > 0 && <span className="text-chat-diff-added">+{totalAdded}</span>}
            {totalAdded > 0 && totalRemoved > 0 && <span className="mx-1 text-chat-foreground-faint"> </span>}
            {totalRemoved > 0 && <span className="text-chat-diff-removed">-{totalRemoved}</span>}
          </span>
        )}
        <ChevronRight
          aria-hidden
          className={cn(
            'size-3.5 shrink-0 text-chat-foreground-faint transition-transform',
            open && 'rotate-90',
          )}
        />
        <span className="ml-auto inline-flex h-6 shrink-0 items-center rounded-full border border-border/80 bg-background/60 px-2.5 text-[11.5px] font-medium text-chat-foreground-strong">
          {open ? '收起' : '查看变更'}
        </span>
      </button>

      {open && (
        <div className="divide-y divide-chat-code-border/50 border-t border-chat-code-border/60">
          {files.map((file) => {
            const hasDiff = file.latestLines.length > 0
            const isFileOpen = Boolean(expandedPaths[file.path])
            return (
              <div key={file.path} className="min-w-0">
                <div className="flex min-h-8 items-center">
                  <button
                    type="button"
                    disabled={!hasDiff}
                    aria-expanded={hasDiff ? isFileOpen : undefined}
                    onClick={() => hasDiff && toggleFile(file.path)}
                    title={file.path}
                    className={cn(
                      'flex min-h-8 min-w-0 flex-1 items-center gap-2 px-3 py-1.5 text-left text-xs transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring',
                      hasDiff ? 'cursor-pointer hover:bg-accent/35' : 'cursor-default',
                    )}
                  >
                    <KindIcon kind={file.kind} />
                    <span className="shrink-0 font-mono text-[12px] font-medium text-chat-foreground-strong">
                      {file.basename}
                    </span>
                    {file.dir && (
                      <span className="min-w-0 truncate font-mono text-[11px] text-chat-foreground-faint">
                        {file.dir}
                      </span>
                    )}
                    {file.editCount > 1 && (
                      <span className="shrink-0 rounded bg-muted px-1.5 py-0.5 font-mono text-[10px] tabular-nums text-chat-foreground-faint">
                        ×{file.editCount}
                      </span>
                    )}
                    <span className="ml-auto flex shrink-0 items-center gap-2">
                      {(file.added > 0 || file.removed > 0) && (
                        <span className="font-mono text-[11px] tabular-nums">
                          {file.added > 0 && (
                            <span className="text-chat-diff-added">+{file.added}</span>
                          )}
                          {file.added > 0 && file.removed > 0 && (
                            <span className="mx-1 text-chat-foreground-faint">/</span>
                          )}
                          {file.removed > 0 && (
                            <span className="text-chat-diff-removed">-{file.removed}</span>
                          )}
                        </span>
                      )}
                      {hasDiff && (
                        <ChevronRight
                          aria-hidden
                          className={cn(
                            'size-3.5 shrink-0 text-chat-foreground-faint transition-transform',
                            isFileOpen && 'rotate-90',
                          )}
                        />
                      )}
                    </span>
                  </button>
                  {onOpenFile && (
                    <button
                      type="button"
                      onClick={() => onOpenFile(file.path)}
                      aria-label={`在右侧打开 ${file.basename}`}
                      title="在右侧文件浏览器打开"
                      className="mr-2 flex size-6 shrink-0 items-center justify-center rounded-md text-chat-foreground-faint transition-colors hover:bg-accent hover:text-chat-foreground"
                    >
                      <ExternalLink className="size-3" />
                    </button>
                  )}
                </div>

                {isFileOpen && hasDiff && (
                  <div className="bg-background/40 px-2.5 pt-1 pb-2.5">
                    <DiffLinesView lines={file.latestLines} />
                  </div>
                )}
              </div>
            )
          })}
        </div>
      )}
    </div>
  )
}
