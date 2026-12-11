import { useMemo, useState } from 'react'
import {
  AlertCircle,
  Check,
  ChevronRight,
  Copy,
  ExternalLink,
  FilePen,
  FileText,
  Globe,
  Loader2,
  Search,
  Terminal,
  Wrench,
} from 'lucide-react'
import type { ToolResultEvent, ToolStartEvent, WebResultLink } from '@/lib/chat/events'
import { copyText } from '@/lib/clipboard'
import { cn } from '@/lib/utils'
import { DiffLinesView, type DiffLine } from './DiffCard'
import { MediaGallery } from './MediaGallery'

const PREVIEW_CHAR_LIMIT = 4000

type ToolCategory = 'cmd' | 'read' | 'edit' | 'search' | 'web' | 'other'

interface ToolPresentation {
  category: ToolCategory
  verb: string | null
  isFileTarget: boolean
}

function classifyTool(name: string): ToolPresentation {
  const n = name.toLowerCase()
  if (
    n.includes('bash') ||
    n.includes('shell') ||
    n.includes('exec') ||
    n.includes('cmd') ||
    n === 'run' ||
    n.includes('run_command') ||
    n.includes('terminal')
  ) {
    return { category: 'cmd', verb: '运行', isFileTarget: false }
  }
  if (n.includes('write') && !n.includes('todo')) {
    return { category: 'edit', verb: '写入', isFileTarget: true }
  }
  if (n.includes('edit') || n.includes('patch') || n.includes('replace')) {
    return { category: 'edit', verb: '编辑', isFileTarget: true }
  }
  if (
    n.includes('read') ||
    n.includes('view_file') ||
    n.includes('view_code') ||
    n === 'view' ||
    n.includes('cat')
  ) {
    return { category: 'read', verb: '读取', isFileTarget: true }
  }
  if (
    n.includes('web') ||
    n.includes('fetch') ||
    n.includes('http') ||
    n.includes('url')
  ) {
    return {
      category: 'web',
      verb: n.includes('search') ? '搜索' : '抓取',
      isFileTarget: false,
    }
  }
  if (
    n.includes('grep') ||
    n.includes('glob') ||
    n.includes('search') ||
    n.includes('find') ||
    n.includes('list_dir')
  ) {
    return { category: 'search', verb: '搜索', isFileTarget: false }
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

const FILE_PATH_KEYS = new Set([
  'file_path',
  'path',
  'Path',
  'TargetFile',
  'target_file',
  'AbsolutePath',
  'DirectoryPath',
  'SearchPath',
  'CodeFile',
])

const COMMAND_KEYS = new Set(['command', 'cmd', 'CommandLine', 'command_line'])

const SUMMARY_KEYS = [
  'file_path',
  'path',
  'Path',
  'TargetFile',
  'target_file',
  'AbsolutePath',
  'DirectoryPath',
  'SearchPath',
  'command',
  'cmd',
  'CommandLine',
  'command_line',
  'pattern',
  'Pattern',
  'query',
  'Query',
  'url',
  'Url',
  'URL',
  'toolSummary',
  'description',
  'Description',
  'prompt',
  'Prompt',
  'Cwd',
  'cwd',
]

function summarizeToolInput(
  input: unknown,
  isFileTarget: boolean,
  category: ToolCategory,
): { display: string; full: string } {
  if (typeof input === 'string') {
    const first = input.trim().split('\n')[0] || ''
    const display =
      category === 'cmd' && first && !first.startsWith('$')
        ? `$ ${first.slice(0, 118)}`
        : first.slice(0, 120)
    return { display, full: first }
  }
  if (!input || typeof input !== 'object' || Array.isArray(input)) {
    return { display: '', full: '' }
  }
  const rec = input as Record<string, unknown>
  for (const k of SUMMARY_KEYS) {
    const v = rec[k]
    if (typeof v === 'string' && v.trim()) {
      const full = v.trim().split('\n')[0]
      if (isFileTarget || FILE_PATH_KEYS.has(k)) {
        return { display: shortenPath(full), full }
      }
      if (category === 'cmd' || COMMAND_KEYS.has(k)) {
        const prefix = full.startsWith('$') ? '' : '$ '
        return { display: `${prefix}${full}`.slice(0, 120), full }
      }
      return { display: full.slice(0, 120), full }
    }
  }
  return { display: '', full: '' }
}

function extractInlineDiff(
  input: unknown,
): { lines?: DiffLine[]; rawDiff?: string } | null {
  if (!input || typeof input !== 'object' || Array.isArray(input)) return null
  const rec = input as Record<string, unknown>

  // Unified diff or *** Begin Patch payload
  const rawPatch =
    (typeof rec.patch === 'string' && rec.patch) ||
    (typeof rec.Patch === 'string' && rec.Patch) ||
    (typeof rec.diff === 'string' && rec.diff) ||
    ''
  if (rawPatch.trim()) {
    return { rawDiff: rawPatch }
  }

  const pairs: Array<{ oldStr: string; newStr: string }> = []
  const pushPair = (oldVal: unknown, newVal: unknown) => {
    if (typeof oldVal === 'string' && typeof newVal === 'string') {
      pairs.push({ oldStr: oldVal, newStr: newVal })
    }
  }

  pushPair(rec.old_string, rec.new_string)
  if (pairs.length === 0) pushPair(rec.Target, rec.Replacement)
  if (pairs.length === 0) pushPair(rec.TargetContent, rec.ReplacementContent)

  const editLists = [rec.edits, rec.Edits, rec.ReplacementChunks]
  for (const list of editLists) {
    if (!Array.isArray(list)) continue
    for (const item of list) {
      if (item && typeof item === 'object') {
        const e = item as Record<string, unknown>
        if (typeof e.old_string === 'string' && typeof e.new_string === 'string') {
          pairs.push({ oldStr: e.old_string, newStr: e.new_string })
        } else if (typeof e.Target === 'string' && typeof e.Replacement === 'string') {
          pairs.push({ oldStr: e.Target, newStr: e.Replacement })
        } else if (
          typeof e.TargetContent === 'string' &&
          typeof e.ReplacementContent === 'string'
        ) {
          pairs.push({ oldStr: e.TargetContent, newStr: e.ReplacementContent })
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

  return lines.length > 0 ? { lines } : null
}

function extractCommandText(input: unknown): { command: string; cwd?: string } | null {
  if (!input || typeof input !== 'object' || Array.isArray(input)) return null
  const rec = input as Record<string, unknown>
  const cmd =
    (typeof rec.command === 'string' && rec.command.trim()) ||
    (typeof rec.cmd === 'string' && rec.cmd.trim()) ||
    (typeof rec.CommandLine === 'string' && rec.CommandLine.trim()) ||
    (typeof rec.command_line === 'string' && rec.command_line.trim()) ||
    ''
  if (!cmd) return null
  const cwd =
    (typeof rec.cwd === 'string' && rec.cwd.trim()) ||
    (typeof rec.Cwd === 'string' && rec.Cwd.trim()) ||
    undefined
  return { command: cmd, cwd }
}

function formatDurationMs(ms?: number): string {
  if (typeof ms !== 'number' || !Number.isFinite(ms) || ms <= 0) return ''
  if (ms < 1000) return `${Math.round(ms)}ms`
  if (ms < 60_000) return `${(ms / 1000).toFixed(ms >= 10_000 ? 0 : 1)}s`
  const totalSec = Math.round(ms / 1000)
  const m = Math.floor(totalSec / 60)
  const s = totalSec % 60
  return s > 0 ? `${m}m ${s}s` : `${m}m`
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

function isSafeExternalUrl(raw: string): boolean {
  const lower = raw.trim().toLowerCase()
  return lower.startsWith('http://') || lower.startsWith('https://')
}

function formatLinkHost(raw: string): string {
  try {
    const u = new URL(raw)
    return u.hostname + (u.pathname && u.pathname !== '/' ? u.pathname : '')
  } catch {
    return raw
  }
}

function WebResultsList({ results }: { results: WebResultLink[] }) {
  if (!results || results.length === 0) return null
  return (
    <div className="overflow-hidden rounded-lg border border-chat-code-border bg-chat-code-surface">
      <div className="flex h-7 items-center gap-1.5 border-b border-chat-code-border/60 px-2.5 text-[11px] text-chat-foreground-faint">
        <Globe aria-hidden className="size-3 shrink-0" />
        <span>网页结果 ({results.length})</span>
      </div>
      <div className="divide-y divide-chat-code-border/50">
        {results.map((item, idx) => {
          const safe = isSafeExternalUrl(item.url)
          return (
            <div key={`${item.url}:${idx}`} className="px-2.5 py-2 text-xs">
              {safe ? (
                <a
                  href={item.url}
                  target="_blank"
                  rel="noopener noreferrer"
                  className="group/link inline-flex max-w-full items-center gap-1 font-medium text-[var(--info)] hover:underline"
                >
                  <span className="truncate">{item.title || item.url}</span>
                  <ExternalLink className="size-3 shrink-0 opacity-70 transition-opacity group-hover/link:opacity-100" />
                </a>
              ) : (
                <div className="truncate font-medium text-chat-foreground">
                  {item.title || item.url}
                </div>
              )}
              <div className="truncate font-mono text-[10.5px] text-chat-foreground-faint">
                {formatLinkHost(item.url)}
              </div>
              {item.snippet && (
                <p className="mt-0.5 line-clamp-2 text-[11.5px] leading-snug text-chat-foreground-faint">
                  {item.snippet}
                </p>
              )}
            </div>
          )
        })}
      </div>
    </div>
  )
}

function DetailSurface({
  label,
  sublabel,
  content,
  isError = false,
  truncated = false,
}: {
  label?: string
  sublabel?: string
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
        <div className="flex min-w-0 items-center gap-1.5 text-[11px] text-chat-foreground-faint">
          {label && <span className="shrink-0">{label}</span>}
          {sublabel && (
            <span className="truncate font-mono text-[10.5px] opacity-80" title={sublabel}>
              {sublabel}
            </span>
          )}
          {truncated && (
            <span className="shrink-0 rounded bg-muted px-1 py-0.5 text-[10px]">已截断</span>
          )}
        </div>
        <div className="flex shrink-0 items-center gap-1">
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
      if (presentation.isFileTarget) {
        return { display: shortenPath(full), full }
      }
      if (presentation.category === 'cmd' && !full.startsWith('$')) {
        return { display: `$ ${full}`, full }
      }
      return { display: full, full }
    }
    return summarizeToolInput(start.input, presentation.isFileTarget, presentation.category)
  }, [start.summary, start.input, presentation.isFileTarget, presentation.category])

  const inlineDiff = useMemo(() => (open ? extractInlineDiff(start.input) : null), [open, start.input])
  const commandInfo = useMemo(() => (open ? extractCommandText(start.input) : null), [open, start.input])
  const inputText = useMemo(() => (open ? formatPayload(start.input) : ''), [open, start.input])
  const outputText = useMemo(() => (open && result ? formatPayload(result.output) : ''), [open, result])

  const durationText = useMemo(() => formatDurationMs(result?.duration_ms), [result?.duration_ms])
  const nonZeroExit =
    typeof result?.exit_code === 'number' && Number.isFinite(result.exit_code) && result.exit_code !== 0
      ? result.exit_code
      : null

  const hasMedia = Boolean(result?.media && result.media.length > 0)
  const hasWebResults = Boolean(result?.web_results && result.web_results.length > 0)

  const isRunning = !result
  const isError = !!result?.is_error
  const hasDetail = start.input !== undefined || result !== undefined || hasMedia || hasWebResults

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
            isError ? 'text-destructive/85' : 'text-chat-foreground-faint/80',
          )}
        />

        <span className="shrink-0 text-[12.5px] text-chat-foreground-faint/90 transition-colors group-hover/tool-line:text-chat-foreground">
          {presentation.verb ?? start.name}
        </span>

        {start.mcp_server && (
          <span
            title={`MCP 服务器: ${start.mcp_server}`}
            className="shrink-0 rounded bg-muted px-1.5 py-0.5 font-mono text-[11px] text-chat-foreground-faint"
          >
            {start.mcp_server}
          </span>
        )}

        {target.display && (
          <span
            className="min-w-0 flex-1 truncate font-mono text-[12.5px] text-chat-foreground/85 transition-colors group-hover/tool-line:text-chat-foreground-strong"
            title={target.full}
          >
            {target.display}
          </span>
        )}

        <span className="ml-auto flex shrink-0 items-center gap-1.5 pl-1">
          {nonZeroExit !== null && (
            <span className="rounded bg-destructive/12 px-1.5 py-0.5 font-mono text-[11.5px] font-medium tabular-nums text-destructive">
              exit {nonZeroExit}
            </span>
          )}

          {durationText && (
            <span className="font-mono text-xs tabular-nums text-chat-foreground-faint">
              {durationText}
            </span>
          )}

          {isRunning ? (
            <Loader2 className="size-3.5 animate-spin text-chat-foreground-faint" />
          ) : isError ? (
            <AlertCircle className="size-4 text-destructive/85" />
          ) : (
            <Check className="size-3.5 text-chat-foreground-faint/75" />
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
            <DiffLinesView lines={inlineDiff.lines} diff={inlineDiff.rawDiff} />
          ) : commandInfo ? (
            <DetailSurface
              label="命令"
              sublabel={commandInfo.cwd ? shortenPath(commandInfo.cwd) : undefined}
              content={commandInfo.command}
            />
          ) : inputText ? (
            <DetailSurface label="参数" content={inputText} />
          ) : null}

          {hasMedia && result?.media && <MediaGallery media={result.media} />}

          {hasWebResults && result?.web_results && (
            <WebResultsList results={result.web_results} />
          )}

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
      : summarizeToolInput(activeTool.input, pres.isFileTarget, pres.category).display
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
