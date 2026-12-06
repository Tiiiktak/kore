import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { AlertTriangle, Bot, ChevronUp, Loader2, RotateCw, X } from 'lucide-react'
import type { ChatEvent, SubagentSummary, ToolResultEvent, ToolStartEvent } from '@/lib/chat/events'
import { fetchSubagentHistory } from '@/lib/chat/transport'
import { cn } from '@/lib/utils'
import { Button } from '@/components/ui/button'
import { MarkdownMessage } from './MarkdownMessage'
import { ThinkingBlock } from './ThinkingBlock'
import { ToolCallCard } from './ToolCallCard'
import { DiffCard } from './DiffCard'
import { BackgroundTaskRow } from './BackgroundTaskRow'
import { TaskListCard } from './TaskListCard'
import { NoticeRow } from './NoticeRow'
import { QuestionCard } from './QuestionCard'

export interface SubagentSheetProps {
  nodeIp: string
  sessionName: string
  pane?: string
  agentId: string
  subagents: SubagentSummary[]
  onSelectAgent: (agentId: string) => void
  onClose: () => void
}

/**
 * Orca-style slide-over Subagent inspection sheet anchored inside the ChatView pane.
 * Loads and renders a subagent's own isolated JSONL transcript via `/api/kore/chat/subagent`
 * without ever mixing subagent turns into the main agent's conversation stream.
 */
export function SubagentSheet({
  nodeIp,
  sessionName,
  pane,
  agentId,
  subagents,
  onSelectAgent,
  onClose,
}: SubagentSheetProps) {
  const [events, setEvents] = useState<ChatEvent[]>([])
  const [loading, setLoading] = useState(true)
  const [loadingMore, setLoadingMore] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [hasMore, setHasMore] = useState(false)
  const [nextBeforeOffset, setNextBeforeOffset] = useState<number | null>(null)
  const scrollRef = useRef<HTMLDivElement>(null)
  const sheetRef = useRef<HTMLDivElement>(null)

  const currentMeta = useMemo(
    () => subagents.find((s) => s.agent_id === agentId),
    [subagents, agentId],
  )

  const loadInitial = useCallback(async () => {
    setLoading(true)
    setError(null)
    try {
      const resp = await fetchSubagentHistory(nodeIp, sessionName, agentId, {
        limit: 50,
        pane,
      })
      if (!resp.ok) {
        setError(resp.error || '无法读取子 Agent 会话记录')
        setEvents([])
        setHasMore(false)
        setNextBeforeOffset(null)
      } else {
        setEvents(resp.events || [])
        setHasMore(Boolean(resp.has_more))
        setNextBeforeOffset(resp.next_before_offset ?? null)
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
      setEvents([])
    } finally {
      setLoading(false)
    }
  }, [nodeIp, sessionName, agentId, pane])

  useEffect(() => {
    void loadInitial()
  }, [loadInitial])

  useEffect(() => {
    sheetRef.current?.focus({ preventScroll: true })
  }, [agentId])

  // Snap to bottom once initial transcript finishes loading
  useEffect(() => {
    if (loading) return
    const el = scrollRef.current
    if (el) el.scrollTop = el.scrollHeight
  }, [loading, agentId])

  const loadOlder = async () => {
    if (loadingMore || !hasMore || nextBeforeOffset === null) return
    setLoadingMore(true)
    try {
      const resp = await fetchSubagentHistory(nodeIp, sessionName, agentId, {
        limit: 60,
        before_offset: nextBeforeOffset,
        pane,
      })
      if (resp.ok) {
        const el = scrollRef.current
        const prevHeight = el?.scrollHeight ?? 0
        const prevTop = el?.scrollTop ?? 0
        const seen = new Set<string>()
        const merged: ChatEvent[] = []
        for (const ev of [...(resp.events || []), ...events]) {
          if (ev.id && !seen.has(ev.id)) {
            seen.add(ev.id)
            merged.push(ev)
          }
        }
        setEvents(merged)
        setHasMore(Boolean(resp.has_more))
        setNextBeforeOffset(resp.next_before_offset ?? null)
        requestAnimationFrame(() => {
          if (el) el.scrollTop = prevTop + (el.scrollHeight - prevHeight)
        })
      }
    } finally {
      setLoadingMore(false)
    }
  }

  const { toolResults, toolStartIds } = useMemo(() => {
    const tr: Record<string, ToolResultEvent> = {}
    const tsIds = new Set<string>()
    for (const ev of events) {
      if (ev.type === 'tool_result' && ev.tool_id) tr[ev.tool_id] = ev
      if (ev.type === 'tool_start' && ev.tool_id) tsIds.add(ev.tool_id)
    }
    return { toolResults: tr, toolStartIds: tsIds }
  }, [events])

  const inspectableSiblings = useMemo(
    () => subagents.filter((s) => s.has_transcript),
    [subagents],
  )

  return (
    <>
      {/* Backdrop scrim */}
      <div
        aria-hidden
        onClick={onClose}
        className="absolute inset-0 z-30 bg-black/35 backdrop-blur-[1px]"
      />

      {/* Slide-up sheet (82% of chat pane, min 320px) */}
      <div
        ref={sheetRef}
        role="dialog"
        aria-modal="true"
        aria-label={`子 Agent 会话：${currentMeta?.label || agentId}`}
        data-chat-subagent-sheet=""
        tabIndex={-1}
        onKeyDown={(e) => {
          if (e.key === 'Escape') {
            e.stopPropagation()
            onClose()
          }
        }}
        className="bg-chat-canvas border-chat-composer-border absolute inset-x-0 bottom-0 z-40 flex h-[84%] min-h-[320px] max-h-full flex-col overflow-hidden rounded-t-2xl border-t shadow-[0_-12px_32px_rgba(0,0,0,0.28)] outline-none"
      >
        {/* Sheet Header */}
        <div className="border-border/70 flex shrink-0 items-center justify-between gap-2 border-b px-4 py-2.5">
          <div className="flex min-w-0 items-center gap-2">
            <span className="flex size-6 shrink-0 items-center justify-center rounded-md bg-muted text-chat-foreground">
              <Bot className="size-3.5" />
            </span>
            <div className="min-w-0">
              <div className="flex items-center gap-1.5">
                <span className="truncate text-[13px] font-semibold text-chat-foreground-strong">
                  {currentMeta?.label || currentMeta?.name || agentId}
                </span>
                {currentMeta?.agent_type &&
                  currentMeta.agent_type !== (currentMeta.label || currentMeta.name) && (
                    <span className="shrink-0 rounded bg-muted px-1.5 py-0.5 font-mono text-[10px] text-chat-foreground-faint">
                      {currentMeta.agent_type}
                    </span>
                  )}
                {currentMeta?.model && (
                  <span className="hidden shrink-0 font-mono text-[10.5px] text-chat-foreground-faint sm:inline">
                    · {currentMeta.model}
                  </span>
                )}
              </div>
              <div className="truncate font-mono text-[10.5px] text-chat-foreground-faint">
                子 Agent 独立会话 · {agentId}
              </div>
            </div>
          </div>

          <div className="flex shrink-0 items-center gap-1">
            <button
              type="button"
              onClick={() => void loadInitial()}
              aria-label="刷新子会话"
              title="刷新子会话"
              className="flex size-7 items-center justify-center rounded-md text-chat-foreground-faint transition-colors hover:bg-accent hover:text-chat-foreground"
            >
              <RotateCw className={cn('size-3.5', loading && 'animate-spin')} />
            </button>
            <button
              type="button"
              onClick={onClose}
              aria-label="关闭子会话面板"
              title="关闭 (Esc)"
              className="flex size-7 items-center justify-center rounded-md text-chat-foreground-faint transition-colors hover:bg-accent hover:text-chat-foreground"
            >
              <X className="size-4" />
            </button>
          </div>
        </div>

        {/* Sibling subagent switcher bar when multiple subagents exist */}
        {inspectableSiblings.length > 1 && (
          <div className="border-border/50 scrollbar-sleek flex shrink-0 items-center gap-1 overflow-x-auto border-b px-4 py-1.5">
            {inspectableSiblings.map((sa) => {
              const active = sa.agent_id === agentId
              return (
                <button
                  key={sa.agent_id}
                  type="button"
                  onClick={() => onSelectAgent(sa.agent_id)}
                  className={cn(
                    'inline-flex shrink-0 items-center gap-1.5 rounded-md px-2 py-1 text-[11.5px] transition-colors',
                    active
                      ? 'bg-accent font-medium text-chat-foreground-strong'
                      : 'text-chat-foreground-faint hover:bg-accent/50 hover:text-chat-foreground',
                  )}
                >
                  <span
                    className={cn(
                      'relative inline-block size-1.5 rounded-full',
                      sa.state === 'working'
                        ? 'bg-[var(--st-busy)] text-[var(--st-busy)] kore-pulse'
                        : sa.state === 'failed'
                          ? 'bg-destructive'
                          : 'bg-[var(--ok)]',
                    )}
                  />
                  <span>{sa.label || sa.name || sa.agent_id.slice(0, 12)}</span>
                </button>
              )
            })}
          </div>
        )}

        {/* Subagent isolated transcript body */}
        <div
          ref={scrollRef}
          className="scrollbar-sleek min-h-0 flex-1 overflow-y-auto px-4 py-4 sm:px-6"
        >
          <div className="mx-auto flex w-full max-w-[44rem] flex-col gap-3">
            {hasMore && (
              <div className="flex justify-center">
                <button
                  type="button"
                  disabled={loadingMore}
                  onClick={() => void loadOlder()}
                  className="inline-flex h-7 items-center gap-1.5 rounded-full border border-border/70 bg-chat-composer-surface/80 px-3 text-xs text-chat-foreground-faint transition-colors hover:bg-accent hover:text-chat-foreground disabled:opacity-50"
                >
                  {loadingMore ? (
                    <>
                      <Loader2 className="size-3 animate-spin" />
                      <span>加载中…</span>
                    </>
                  ) : (
                    <>
                      <ChevronUp className="size-3.5" />
                      <span>加载更早子会话记录</span>
                    </>
                  )}
                </button>
              </div>
            )}

            {loading && events.length === 0 && (
              <div className="flex items-center justify-center gap-2 py-16 text-xs text-chat-foreground-faint">
                <Loader2 className="size-4 animate-spin" />
                <span>正在读取子 Agent 会话…</span>
              </div>
            )}

            {error && (
              <div className="flex items-start gap-2 rounded-xl border border-destructive/25 bg-destructive/5 px-3.5 py-2.5 text-xs text-destructive">
                <AlertTriangle className="mt-0.5 size-4 shrink-0" />
                <div className="min-w-0 flex-1">
                  <div>{error}</div>
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    onClick={() => void loadInitial()}
                    className="mt-2 h-7 text-xs"
                  >
                    重试
                  </Button>
                </div>
              </div>
            )}

            {!loading && !error && events.length === 0 && (
              <div className="py-16 text-center text-xs text-chat-foreground-faint">
                该子 Agent 暂无可展示的对话事件。
              </div>
            )}

            {events.map((ev) => {
              if (ev.type === 'usage' || ev.type === 'status' || ev.type === 'turn_end') return null
              if (ev.type === 'tool_result' && ev.tool_id && toolStartIds.has(ev.tool_id)) {
                return null
              }
              switch (ev.type) {
                case 'user_message':
                  return (
                    <div key={ev.id} className="flex justify-end">
                      <div className="max-w-[85%] rounded-2xl border border-chat-user-border bg-chat-user-surface px-3.5 py-2 text-[13px] leading-relaxed whitespace-pre-wrap break-words text-chat-foreground-strong">
                        {ev.text}
                      </div>
                    </div>
                  )
                case 'thinking':
                  return <ThinkingBlock key={ev.id} text={ev.text} defaultOpen={false} />
                case 'assistant_message':
                case 'assistant_delta':
                  return (
                    <div
                      key={ev.id}
                      className="select-text text-[13.5px] leading-[1.6] text-chat-foreground"
                    >
                      <MarkdownMessage content={ev.text} />
                    </div>
                  )
                case 'tool_start':
                  return (
                    <ToolCallCard
                      key={ev.id}
                      start={ev}
                      result={toolResults[ev.tool_id]}
                      defaultOpen={false}
                    />
                  )
                case 'tool_result': {
                  const syntheticStart: ToolStartEvent = {
                    v: 1,
                    id: `${ev.id}-start`,
                    seq: ev.seq,
                    ts: ev.ts,
                    session_id: ev.session_id,
                    provider: ev.provider,
                    type: 'tool_start',
                    tool_id: ev.tool_id,
                    name: ev.name || 'tool',
                    input: undefined,
                  }
                  return (
                    <ToolCallCard
                      key={ev.id}
                      start={syntheticStart}
                      result={ev}
                      defaultOpen={false}
                    />
                  )
                }
                case 'file_change':
                  return <DiffCard key={ev.id} event={ev} />
                case 'background_task':
                  return <BackgroundTaskRow key={ev.id} event={ev} />
                case 'task_list':
                  return <TaskListCard key={ev.id} event={ev} presentation="inline" />
                case 'notice':
                  return <NoticeRow key={ev.id} event={ev} />
                case 'question':
                  return <QuestionCard key={ev.id} event={ev} />
                case 'error':
                  return (
                    <div
                      key={ev.id}
                      className="rounded-lg border border-destructive/25 bg-destructive/5 px-3 py-2 text-xs text-destructive"
                    >
                      {ev.message}
                    </div>
                  )
                default:
                  return null
              }
            })}
          </div>
        </div>
      </div>
    </>
  )
}
