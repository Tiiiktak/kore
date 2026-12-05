import { useMemo, useState } from 'react'
import {
  AlertCircle,
  Check,
  ChevronRight,
  Copy,
  FilePen,
  FileText,
  Globe,
  Loader2,
  Search,
  Terminal,
  Wrench,
} from 'lucide-react'
import type { ToolResultEvent, ToolStartEvent } from '@/lib/chat/events'
import { copyText } from '@/lib/clipboard'
import { cn } from '@/lib/utils'
import { DiffLinesView, type DiffLine } from './DiffCard'

const PREVIEW_CHAR_LIMIT = 4000

type ToolCategory = 'cmd' | 'read' | 'edit' | 'search' | 'web' | 'other'

interface ToolPresentation {
  category: ToolCategory
  verb: string | null
  isFileTarget: boolean
}

function classifyTool(name: string): ToolPresentation {
  const n = name.toLowerCase()
  if (n.includes('bash') || n.includes('shell') || n.includes('exec') || n.includes('cmd') || n === 'run') {
    return { category: 'cmd', verb: '运行', isFileTarget: false }
  }
  if (n.includes('write') && !n.includes('todo')) {
    return { category: 'edit', verb: '写入', isFileTarget: true }
  }
  if (n.includes('edit') || n.includes('patch') || n.includes('replace')) {
    return { category: 'edit', verb: '编辑', isFileTarget: true }
  }
  if (n.includes('read') || n.includes('view_file') || n === 'view' || n.includes('cat')) {
    return { category: 'read', verb: '读取', isFileTarget: true }
  }
  if (n.includes('grep') || n.includes('glob') || n.includes('search') || n.includes('find')) {
    return { category: 'search', verb: '搜索', isFileTarget: false }
  }
  if (n.includes('web') || n.includes('fetch') || n.includes('http') || n.includes('url')) {
    return { category: 'web', verb: '抓取', isFileTarget: false }
  }
  return { category: 'other', verb: null, isFileTarget: false }
}

function CategoryIcon({ category, className }: { category: ToolCategory; className?: string }) {
  switch (category) {
    case 'cmd':
      return <Terminal className={className} />
    case 'edit':
      return <FilePen className={className} />
    case 'read':
      return <FileText className={className} />
    case 'search':
      return <Search className={className} />
    case 'web':
      return <Globe className={className} />
    default:
      return <Wrench className={className} />
  }
}

function shortenPath(raw: string): string {
  const trimmed = raw.trim()
  if (!trimmed.includes('/')) return trimmed
  const parts = trimmed.split('/').filter(Boolean)
  if (parts.length <= 2) return trimmed
  return parts.slice(-2).join('/')
}

function summarizeToolInput(input: unknown, isFileTarget: boolean): { display: string; full: string } {
  if (typeof input === 'string') {
    const first = input.trim().split('\n')[0] || ''
    return { display: first.slice(0, 120), full: first }
  }
  if (!input || typeof input !== 'object' || Array.isArray(input)) {
    return { display: '', full: '' }
  }
  const rec = input as Record<string, unknown>
  const keys = ['file_path', 'path', 'command', 'cmd', 'pattern', 'query', 'url', 'description', 'prompt']
  for (const k of keys) {
    const v = rec[k]
    if (typeof v === 'string' && v.trim()) {
      const full = v.trim().split('\n')[0]
      const display = (isFileTarget || k === 'file_path' || k === 'path')
        ? shortenPath(full)
        : full.slice(0, 120)
      return { display, full }
    }
  }
  return { display: '', full: '' }
}

function extractInlineDiff(input: unknown): DiffLine[] | null {
  if (!input || typeof input !== 'object' || Array.isArray(input)) return null
  const rec = input as Record<string, unknown>

  const pairs: Array<{ oldStr: string; newStr: string }> = []
  if (typeof rec.old_string === 'string' && typeof rec.new_string === 'string') {
    pairs.push({ oldStr: rec.old_string, newStr: rec.new_string })
  } else if (Array.isArray(rec.edits)) {
    for (const item of rec.edits) {
      if (item && typeof item === 'object') {
        const e = item as Record<string, unknown>
        if (typeof e.old_string === 'string' && typeof e.new_string === 'string') {
          pairs.push({ oldStr: e.old_string, newStr: e.new_string })
        }
      }
    }
  }

  if (pairs.length === 0) return null

  const lines: DiffLine[] = []
  pairs.forEach((pair, idx) => {
    if (idx > 0) {
      lines.push({ kind: 'header', text: '···' })
    }
    if (pair.oldStr.length > 0) {
      for (const l of pair.oldStr.split('\n')) {
        lines.push({ kind: 'del', text: `-${l}` })
      }
    }
    if (pair.newStr.length > 0) {
      for (const l of pair.newStr.split('\n')) {
        lines.push({ kind: 'add', text: `+${l}` })
      }
    }
  })

  return lines.length > 0 ? lines : null
}

function extractCommandText(input: unknown): string | null {
  if (!input || typeof input !== 'object' || Array.isArray(input)) return null
  const rec = input as Record<string, unknown>
  if (typeof rec.command === 'string' && rec.command.trim()) return rec.command.trim()
  if (typeof rec.cmd === 'string' && rec.cmd.trim()) return rec.cmd.trim()
  return null
}

function formatPayload(value: unknown): string {
  if (value === null || value === undefined) return ''
  if (typeof value === 'string') return value
  try {
    return JSON.stringify(value, null, 2)
  } catch {
    return String(value)
  }
}

function DetailSurface({
  label,
  content,
  isError = false,
  truncated = false,
}: {
  label?: string
  content: string
  isError?: boolean
  truncated?: boolean
}) {
  const [showFull, setShowFull] = useState(false)
  const [copied, setCopied] = useState(false)

  const overLimit = content.length > PREVIEW_CHAR_LIMIT
  const displayed = overLimit && !showFull ? content.slice(0, PREVIEW_CHAR_LIMIT) + '\n…' : content

  const onCopy = async () => {
    const ok = await copyText(content)
    if (ok) {
      setCopied(true)
      setTimeout(() => setCopied(false), 1500)
    }
  }

  return (
    <div
      className={cn(
        'overflow-hidden rounded-lg border',
        isError
          ? 'border-destructive/30 bg-destructive/5'
          : 'border-chat-code-border bg-chat-code-surface',
      )}
    >
      <div className="flex h-7 items-center justify-between gap-2 border-b border-chat-code-border/60 px-2.5">
        <div className="flex items-center gap-1.5 text-[11px] text-chat-foreground-faint">
          {label && <span>{label}</span>}
          {truncated && (
            <span className="rounded bg-muted px-1 py-0.5 text-[10px]">已截断</span>
          )}
        </div>
        <div className="flex items-center gap-1">
          {overLimit && (
            <button
              type="button"
              onClick={() => setShowFull((v) => !v)}
              className="rounded px-1.5 py-0.5 text-[11px] text-chat-foreground-faint transition-colors hover:text-chat-foreground"
            >
              {showFull ? '收起' : `展开全部 (${Math.round(content.length / 1000)}k)`}
            </button>
          )}
          <button
            type="button"
            onClick={onCopy}
            aria-label={label ? `复制${label}` : '复制'}
            className="inline-flex items-center gap-1 rounded px-1.5 py-0.5 text-[11px] text-chat-foreground-faint transition-colors hover:text-chat-foreground"
          >
            {copied ? <Check className="size-3 text-[var(--ok)]" /> : <Copy className="size-3" />}
            <span>{copied ? '已复制' : '复制'}</span>
          </button>
        </div>
      </div>
      <pre
        className={cn(
          'scrollbar-sleek max-h-64 overflow-auto px-2.5 py-2 font-mono text-[12px] leading-[1.55] whitespace-pre-wrap break-words',
          isError ? 'text-destructive' : 'text-chat-foreground',
        )}
      >
        {displayed || '(空)'}
      </pre>
    </div>
  )
}

export function ToolCallCard({
  start,
  result,
  defaultOpen = false,
  className,
}: {
  start: ToolStartEvent
  result?: ToolResultEvent
  defaultOpen?: boolean
  className?: string
}) {
  const baseOpen = defaultOpen || !!result?.is_error
  const [override, setOverride] = useState<{ base: boolean; open: boolean } | null>(null)
  const open = override && override.base === baseOpen ? override.open : baseOpen

  const presentation = useMemo(() => classifyTool(start.name), [start.name])
  const target = useMemo(() => {
    if (start.summary?.trim()) {
      const full = start.summary.trim()
      return { display: presentation.isFileTarget ? shortenPath(full) : full, full }
    }
    return summarizeToolInput(start.input, presentation.isFileTarget)
  }, [start.summary, start.input, presentation.isFileTarget])

  const inlineDiff = useMemo(() => (open ? extractInlineDiff(start.input) : null), [open, start.input])
  const commandText = useMemo(() => (open ? extractCommandText(start.input) : null), [open, start.input])
  const inputText = useMemo(() => (open ? formatPayload(start.input) : ''), [open, start.input])
  const outputText = useMemo(() => (open && result ? formatPayload(result.output) : ''), [open, result])

  const isRunning = !result
  const isError = !!result?.is_error
  const hasDetail = start.input !== undefined || result !== undefined

  return (
    <div className={cn('min-w-0', className)}>
      <button
        type="button"
        onClick={() => hasDetail && setOverride({ base: baseOpen, open: !open })}
        aria-expanded={hasDetail ? open : undefined}
        className={cn(
          'group/tool-line flex min-h-6.5 w-full items-center gap-2 rounded-md py-0.5 text-left text-[13px] transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring',
          hasDetail ? 'cursor-pointer' : 'cursor-default',
        )}
      >
        <CategoryIcon
          category={presentation.category}
          className={cn(
            'size-3.5 shrink-0',
            isError ? 'text-destructive/80' : 'text-chat-foreground-faint',
          )}
        />

        <span className="shrink-0 text-chat-foreground-faint transition-colors group-hover/tool-line:text-chat-foreground">
          {presentation.verb ?? start.name}
        </span>

        {target.display && (
          <span
            className="min-w-0 flex-1 truncate font-mono text-[12.5px] text-chat-foreground transition-colors group-hover/tool-line:text-chat-foreground-strong"
            title={target.full}
          >
            {target.display}
          </span>
        )}

        <span className="ml-auto flex shrink-0 items-center gap-1.5 pl-1">
          {isRunning ? (
            <Loader2 className="size-3 animate-spin text-chat-foreground-faint" />
          ) : isError ? (
            <AlertCircle className="size-3.5 text-destructive/85" />
          ) : (
            <Check className="size-3 text-chat-foreground-faint/75" />
          )}

          {hasDetail && (
            <ChevronRight
              aria-hidden
              className={cn(
                'size-3.5 shrink-0 text-chat-foreground-faint transition-all',
                open
                  ? 'rotate-90 opacity-100'
                  : 'opacity-40 group-hover/tool-line:opacity-100 touch:opacity-80',
              )}
            />
          )}
        </span>
      </button>

      {open && hasDetail && (
        <div className="mt-1 mb-1.5 ml-5.5 flex flex-col gap-1.5">
          {inlineDiff ? (
            <DiffLinesView lines={inlineDiff} />
          ) : commandText ? (
            <DetailSurface label="命令" content={commandText} />
          ) : inputText ? (
            <DetailSurface label="参数" content={inputText} />
          ) : null}

          {result && (outputText || isError) && (
            <DetailSurface
              label={isError ? '错误输出' : '输出'}
              content={outputText}
              isError={isError}
              truncated={result.truncated}
            />
          )}
        </div>
      )}
    </div>
  )
}

function buildGroupSummary(tools: ToolStartEvent[]): { text: string; primaryCategory: ToolCategory } {
  const counts: Record<ToolCategory, number> = {
    read: 0,
    edit: 0,
    cmd: 0,
    search: 0,
    web: 0,
    other: 0,
  }
  const order: ToolCategory[] = []

  for (const t of tools) {
    const cat = classifyTool(t.name).category
    if (counts[cat] === 0) order.push(cat)
    counts[cat]++
  }

  const parts: string[] = []
  for (const cat of order) {
    const n = counts[cat]
    if (n <= 0) continue
    switch (cat) {
      case 'read':
        parts.push(`读取 ${n} 个文件`)
        break
      case 'edit':
        parts.push(`编辑 ${n} 个文件`)
        break
      case 'cmd':
        parts.push(`运行 ${n} 条命令`)
        break
      case 'search':
        parts.push(`搜索 ${n} 次`)
        break
      case 'web':
        parts.push(`抓取 ${n} 个页面`)
        break
      default:
        parts.push(`调用 ${n} 个工具`)
        break
    }
  }

  const primaryCategory = order[0] ?? 'other'
  return {
    text: parts.length > 0 ? parts.join(' · ') : `${tools.length} 个工具步骤`,
    primaryCategory,
  }
}

export function ToolCallGroup({
  tools,
  toolResults,
  defaultOpen = false,
  className,
}: {
  tools: ToolStartEvent[]
  toolResults: Record<string, ToolResultEvent>
  defaultOpen?: boolean
  className?: string
}) {
  const runningTools = tools.filter((t) => !toolResults[t.tool_id])
  const errorCount = tools.filter((t) => toolResults[t.tool_id]?.is_error).length
  const hasRunning = runningTools.length > 0
  const hasError = errorCount > 0

  const baseOpen = defaultOpen || hasError
  const [override, setOverride] = useState<{ base: boolean; open: boolean } | null>(null)
  const open = override && override.base === baseOpen ? override.open : baseOpen

  const { text: summaryText, primaryCategory } = useMemo(() => buildGroupSummary(tools), [tools])
  const activeTool = runningTools[runningTools.length - 1]
  const activeHint = useMemo(() => {
    if (!activeTool) return ''
    const pres = classifyTool(activeTool.name)
    const target = activeTool.summary?.trim()
      ? pres.isFileTarget
        ? shortenPath(activeTool.summary.trim())
        : activeTool.summary.trim()
      : summarizeToolInput(activeTool.input, pres.isFileTarget).display
    return target
  }, [activeTool])

  return (
    <div className={cn('min-w-0', className)}>
      <button
        type="button"
        onClick={() => setOverride({ base: baseOpen, open: !open })}
        aria-expanded={open}
        className="group/tool-run flex min-h-6.5 w-full items-center gap-1.5 rounded-md py-0.5 text-left text-[13px] transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
      >
        <ChevronRight
          aria-hidden
          className={cn(
            'size-3.5 shrink-0 text-chat-foreground-faint transition-transform',
            open && 'rotate-90',
          )}
        />
        <CategoryIcon
          category={activeTool ? classifyTool(activeTool.name).category : primaryCategory}
          className={cn(
            'size-3.5 shrink-0',
            hasError && !hasRunning ? 'text-destructive/80' : 'text-chat-foreground-faint',
          )}
        />
        <span
          className={cn(
            'shrink-0 transition-colors',
            hasRunning
              ? 'shimmer font-medium text-chat-foreground'
              : 'text-chat-foreground-faint group-hover/tool-run:text-chat-foreground',
          )}
        >
          {summaryText}
        </span>

        {hasRunning && activeHint && (
          <span className="min-w-0 truncate font-mono text-[12px] text-chat-foreground-faint">
            {activeHint}
          </span>
        )}

        {!hasRunning && hasError && (
          <span className="shrink-0 text-xs text-destructive/85">· {errorCount} 失败</span>
        )}

        {!hasRunning && !hasError && (
          <Check className="size-3 shrink-0 text-chat-foreground-faint/75" />
        )}
      </button>

      {open && (
        <div className="ml-2 mt-1 flex flex-col gap-0.5 border-l border-border/60 pl-3">
          {tools.map((tool) => (
            <ToolCallCard
              key={tool.id}
              start={tool}
              result={toolResults[tool.tool_id]}
              defaultOpen={defaultOpen}
            />
          ))}
        </div>
      )}
    </div>
  )
}
