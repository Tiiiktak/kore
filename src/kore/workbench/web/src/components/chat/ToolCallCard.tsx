import { useMemo, useState } from 'react'
import {
  AlertCircle,
  Check,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Copy,
  FileCode2,
  FilePenLine,
  Globe,
  Loader2,
  Search,
  Terminal,
  Wrench,
} from 'lucide-react'
import type { ToolResultEvent, ToolStartEvent } from '@/lib/chat/events'
import { copyText } from '@/lib/clipboard'
import { cn } from '@/lib/utils'

const PREVIEW_CHAR_LIMIT = 4000

function ToolIcon({ name, className }: { name: string; className?: string }) {
  const n = name.toLowerCase()
  if (n.includes('bash') || n.includes('shell') || n.includes('exec') || n.includes('cmd') || n.includes('run')) {
    return <Terminal className={className} />
  }
  if (n.includes('edit') || n.includes('write') || n.includes('patch') || n.includes('replace')) {
    return <FilePenLine className={className} />
  }
  if (n.includes('read') || n.includes('file') || n.includes('view')) {
    return <FileCode2 className={className} />
  }
  if (n.includes('grep') || n.includes('glob') || n.includes('search') || n.includes('find')) {
    return <Search className={className} />
  }
  if (n.includes('web') || n.includes('fetch') || n.includes('http') || n.includes('url')) {
    return <Globe className={className} />
  }
  return <Wrench className={className} />
}

function summarizeToolInput(input: unknown): string {
  if (typeof input === 'string') return input.trim().split('\n')[0].slice(0, 120)
  if (!input || typeof input !== 'object' || Array.isArray(input)) return ''
  const rec = input as Record<string, unknown>
  const keys = ['command', 'cmd', 'file_path', 'path', 'pattern', 'query', 'url', 'description', 'prompt']
  for (const k of keys) {
    const v = rec[k]
    if (typeof v === 'string' && v.trim()) {
      return v.trim().split('\n')[0].slice(0, 120)
    }
  }
  return ''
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

function PayloadBlock({
  label,
  content,
  isError = false,
  truncated = false,
}: {
  label: string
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
    <div className="flex flex-col gap-1">
      <div className="flex items-center justify-between gap-2">
        <div className="flex items-center gap-1.5 text-[11px] font-medium text-muted-foreground">
          <span>{label}</span>
          {truncated && (
            <span className="rounded bg-muted px-1.5 py-0.5 text-[10px] font-normal">已截断</span>
          )}
        </div>
        <div className="flex items-center gap-1">
          {overLimit && (
            <button
              type="button"
              onClick={() => setShowFull((v) => !v)}
              className="text-muted-foreground hover:text-foreground rounded px-1.5 py-0.5 text-[11px] transition-colors"
            >
              {showFull ? '收起' : `展开全部 (${Math.round(content.length / 1000)}k)`}
            </button>
          )}
          <button
            type="button"
            onClick={onCopy}
            aria-label={`复制${label}`}
            className="text-muted-foreground hover:text-foreground inline-flex items-center gap-1 rounded px-1.5 py-0.5 text-[11px] transition-colors"
          >
            {copied ? <Check className="size-3 text-[var(--ok)]" /> : <Copy className="size-3" />}
            <span>{copied ? '已复制' : '复制'}</span>
          </button>
        </div>
      </div>
      <pre
        className={cn(
          'max-h-72 overflow-auto rounded-md border border-border px-2.5 py-2 font-mono text-[12px] leading-[1.55] whitespace-pre-wrap break-all',
          isError
            ? 'bg-[var(--bad-bg)] text-[var(--bad)]'
            : 'bg-[var(--term-bg)] text-[#e6edf3]',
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

  const summary = useMemo(
    () => start.summary?.trim() || summarizeToolInput(start.input),
    [start.summary, start.input],
  )
  const inputText = useMemo(() => formatPayload(start.input), [start.input])
  const outputText = useMemo(() => (result ? formatPayload(result.output) : ''), [result])

  const isRunning = !result
  const isError = !!result?.is_error

  return (
    <div className={cn('overflow-hidden rounded-lg border border-border bg-card', className)}>
      <button
        type="button"
        onClick={() => setOverride({ base: baseOpen, open: !open })}
        aria-expanded={open}
        className="hover:bg-muted/40 flex w-full items-center gap-2 px-3 py-2 text-left transition-colors"
      >
        <ToolIcon name={start.name} className="text-muted-foreground size-3.5 shrink-0" />
        <span className="bg-muted text-foreground shrink-0 rounded px-1.5 py-0.5 font-mono text-[11.5px] font-medium">
          {start.name}
        </span>
        {summary && (
          <span className="text-muted-foreground min-w-0 flex-1 truncate font-mono text-[12px]" title={summary}>
            {summary}
          </span>
        )}
        <span
          className={cn(
            'ml-auto inline-flex shrink-0 items-center gap-1 rounded-full px-2 py-0.5 text-[11px] font-medium',
            isRunning && 'bg-[var(--st-busy-bg)] text-[var(--st-busy)]',
            !isRunning && isError && 'bg-[var(--bad-bg)] text-[var(--bad)]',
            !isRunning && !isError && 'bg-[var(--ok-bg)] text-[var(--ok)]',
          )}
        >
          {isRunning ? (
            <>
              <Loader2 className="size-3 animate-spin" />
              <span>运行中</span>
            </>
          ) : isError ? (
            <>
              <AlertCircle className="size-3" />
              <span>失败</span>
            </>
          ) : (
            <>
              <CheckCircle2 className="size-3" />
              <span>完成</span>
            </>
          )}
        </span>
        <span className="text-muted-foreground shrink-0">
          {open ? <ChevronDown className="size-3.5" /> : <ChevronRight className="size-3.5" />}
        </span>
      </button>

      {open && (
        <div className="flex flex-col gap-2.5 border-t border-border px-3 py-2.5">
          {inputText && <PayloadBlock label="输入参数" content={inputText} />}
          {result && (
            <PayloadBlock
              label="输出结果"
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

  const baseOpen = defaultOpen || hasRunning || hasError
  const [override, setOverride] = useState<{ base: boolean; open: boolean } | null>(null)
  const open = override && override.base === baseOpen ? override.open : baseOpen

  const latest = runningTools[runningTools.length - 1] ?? tools[tools.length - 1]
  const latestSummary = useMemo(
    () => (latest ? latest.summary?.trim() || summarizeToolInput(latest.input) : ''),
    [latest],
  )

  return (
    <div className={cn('overflow-hidden rounded-xl border border-border/80 bg-card/70', className)}>
      <button
        type="button"
        onClick={() => setOverride({ base: baseOpen, open: !open })}
        aria-expanded={open}
        className="hover:bg-muted/40 flex w-full items-center gap-2 px-3 py-2 text-left transition-colors"
      >
        <span className="text-muted-foreground shrink-0">
          {open ? <ChevronDown className="size-3.5" /> : <ChevronRight className="size-3.5" />}
        </span>
        <span className="text-foreground shrink-0 text-[12px] font-medium tabular-nums">
          {tools.length} 个工具步骤
        </span>
        {latest && (
          <span className="text-muted-foreground min-w-0 flex-1 truncate font-mono text-[11.5px]">
            · {latest.name}
            {latestSummary ? ` ${latestSummary}` : ''}
          </span>
        )}
        <span
          className={cn(
            'ml-auto inline-flex shrink-0 items-center gap-1 rounded-full px-2 py-0.5 text-[11px] font-medium',
            hasRunning && 'bg-[var(--st-busy-bg)] text-[var(--st-busy)]',
            !hasRunning && hasError && 'bg-[var(--bad-bg)] text-[var(--bad)]',
            !hasRunning && !hasError && 'bg-[var(--ok-bg)] text-[var(--ok)]',
          )}
        >
          {hasRunning ? (
            <>
              <Loader2 className="size-3 animate-spin" />
              <span>运行中</span>
            </>
          ) : hasError ? (
            <>
              <AlertCircle className="size-3" />
              <span>{errorCount} 失败</span>
            </>
          ) : (
            <>
              <CheckCircle2 className="size-3" />
              <span>全部完成</span>
            </>
          )}
        </span>
      </button>

      {open && (
        <div className="flex flex-col gap-2 border-t border-border/70 bg-background/40 p-2">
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
