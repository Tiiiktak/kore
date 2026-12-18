import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { Terminal } from '@xterm/xterm'
import '@xterm/xterm/css/xterm.css'
import {
  Bot,
  Check,
  ChevronUp,
  Copy,
  Loader2,
  MessageSquare,
  SendHorizontal,
  Terminal as TerminalIcon,
} from 'lucide-react'
import { BrandMark } from '@/components/BrandMark'
import { isSignalState, StatusDot } from '@/components/StatusDot'
import { CopyLine } from '@/components/CopyLine'
import { Segmented } from '@/components/Segmented'
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover'
import { MarkdownMessage } from '@/components/chat/MarkdownMessage'
import { ThinkingBlock } from '@/components/chat/ThinkingBlock'
import { ToolCallCard, ToolCallGroup } from '@/components/chat/ToolCallCard'
import { TurnDiffRollup } from '@/components/chat/TurnDiffRollup'
import { AgentMessageRow } from '@/components/chat/AgentMessageRow'
import type {
  ChatDeltaResponse,
  ChatEvent,
  ChatHistoryResponse,
  FileChangeEvent,
  ToolStartEvent,
} from '@/lib/chat/events'
import {
  applyDeltaEvents,
  applyHistory,
  createEmptyChatState,
  prependOlderHistory,
  type ChatSessionState,
} from '@/lib/chat/store'
import type { ShareMode, ShareView } from '@/lib/api'
import { copyText } from '@/lib/clipboard'
import { STATE_LABEL } from '@/lib/kore'
import { BASE } from '@/lib/base'
import { cn } from '@/lib/utils'

interface ShareInfo {
  ok: boolean
  schema_version?: number
  session: string
  node: string
  scope: 'read' | 'chat'
  mode?: ShareMode
  default_view?: ShareView
  label: string
  expires_at: number
  can_chat: boolean
  can_read_chat?: boolean
  can_read_terminal?: boolean
  provider?: string
  runtime?: string
  status?: string
  transcript_bound?: boolean | null
  endpoints?: Record<string, string>
  agent_guide?: string
  error?: string
}

const POLL_MS = 1800

type AssistantPiece =
  | { kind: 'thinking'; id: string; text: string }
  | { kind: 'text'; id: string; text: string }
  | { kind: 'tool_single'; id: string; tool: ToolStartEvent }
  | { kind: 'tool_group'; id: string; tools: ToolStartEvent[] }

type ShareTurn =
  | { kind: 'user'; id: string; text: string }
  | { kind: 'agent_mail'; id: string; event: Extract<ChatEvent, { type: 'agent_message' }> }
  | { kind: 'assistant'; id: string; pieces: AssistantPiece[]; fileChanges: FileChangeEvent[] }

function groupShareTurns(events: ChatEvent[]): ShareTurn[] {
  const turns: ShareTurn[] = []
  let cur: {
    id: string
    pieces: AssistantPiece[]
    toolRun: ToolStartEvent[]
    fileChanges: FileChangeEvent[]
  } | null = null

  const flushTools = () => {
    if (!cur || cur.toolRun.length === 0) return
    if (cur.toolRun.length === 1) {
      const t = cur.toolRun[0]
      cur.pieces.push({ kind: 'tool_single', id: t.id, tool: t })
    } else {
      cur.pieces.push({
        kind: 'tool_group',
        id: `tg:${cur.toolRun[0].id}`,
        tools: cur.toolRun,
      })
    }
    cur.toolRun = []
  }

  const flushAssistant = () => {
    if (!cur) return
    flushTools()
    if (cur.pieces.length > 0 || cur.fileChanges.length > 0) {
      turns.push({
        kind: 'assistant',
        id: cur.id,
        pieces: cur.pieces,
        fileChanges: cur.fileChanges,
      })
    }
    cur = null
  }

  const ensureAssistant = (id: string) => {
    if (!cur) cur = { id, pieces: [], toolRun: [], fileChanges: [] }
    return cur
  }

  for (const ev of events) {
    if (ev.type === 'user_message') {
      flushAssistant()
      if (ev.text.trim()) turns.push({ kind: 'user', id: ev.id, text: ev.text })
    } else if (ev.type === 'agent_message') {
      flushAssistant()
      turns.push({ kind: 'agent_mail', id: ev.id, event: ev })
    } else if (ev.type === 'thinking') {
      if (!ev.text.trim()) continue
      const a = ensureAssistant(ev.id)
      flushTools()
      a.pieces.push({ kind: 'thinking', id: ev.id, text: ev.text })
    } else if (ev.type === 'assistant_message' || ev.type === 'assistant_delta') {
      if (!ev.text.trim()) continue
      const a = ensureAssistant(ev.id)
      flushTools()
      a.pieces.push({ kind: 'text', id: ev.id, text: ev.text })
    } else if (ev.type === 'tool_start') {
      const a = ensureAssistant(ev.id)
      a.toolRun.push(ev)
    } else if (ev.type === 'file_change') {
      const a = ensureAssistant(ev.id)
      a.fileChanges.push(ev)
    }
  }
  flushAssistant()
  return turns
}

// Dual-mode (Chat + Terminal), Agent-friendly share page (/s/<token>).
// Never holds a board token: every request goes exclusively through /api/v2/share/<token>.
export function SharePage({ token }: { token: string }) {
  const base = `${BASE}/api/v2/share/${token}`
  const [info, setInfo] = useState<ShareInfo | null>(null)
  const [dead, setDead] = useState('')
  const [view, setView] = useState<ShareView>('chat')
  const [termState, setTermState] = useState('')
  const [chat, setChat] = useState<ChatSessionState>(() => createEmptyChatState())
  const [loadingOlder, setLoadingOlder] = useState(false)
  const [msg, setMsg] = useState('')
  const [pending, setPending] = useState('')
  const [copiedMd, setCopiedMd] = useState(false)

  const hostRef = useRef<HTMLDivElement>(null)
  const termRef = useRef<Terminal | null>(null)
  const chatScrollRef = useRef<HTMLDivElement>(null)
  const chatRef = useRef<ChatSessionState>(chat)
  chatRef.current = chat

  useEffect(() => {
    fetch(base, { cache: 'no-store' })
      .then((r) => r.json())
      .then((d: ShareInfo) => {
        if (!d.ok) {
          setDead(d.error || '链接无效或已过期')
          return
        }
        setInfo(d)
        const canChatView = d.can_read_chat ?? (d.mode !== 'terminal')
        const canTermView = d.can_read_terminal ?? (d.mode !== 'chat')
        if (!canChatView) {
          setView('terminal')
        } else if (!canTermView) {
          setView('chat')
        } else if (d.default_view === 'terminal' || d.transcript_bound === false) {
          setView(d.default_view || 'terminal')
        } else {
          setView('chat')
        }
      })
      .catch(() => setDead('无法连接到 Kore 看板'))
  }, [base])

  const canReadChat = Boolean(info && (info.can_read_chat ?? info.mode !== 'terminal'))
  const canReadTerminal = Boolean(info && (info.can_read_terminal ?? info.mode !== 'chat'))
  const canToggle = canReadChat && canReadTerminal

  // ---- Conversation feed (initial history + live delta polling) ------------------------------
  const loadChatHistory = useCallback(async () => {
    try {
      const r = await fetch(`${base}/chat?limit=80`, { cache: 'no-store' })
      const d = (await r.json()) as ChatHistoryResponse
      if (r.status === 404) {
        setDead(d.error || '链接已失效')
        return
      }
      if (d.ok) {
        setChat((prev) => applyHistory(prev, d))
        requestAnimationFrame(() => {
          const el = chatScrollRef.current
          if (el) el.scrollTop = el.scrollHeight
        })
      }
    } catch {
      /* transient — next poll retries */
    }
  }, [base])

  useEffect(() => {
    if (!info || !canReadChat || view !== 'chat') return
    let alive = true
    void loadChatHistory()
    const iv = setInterval(async () => {
      if (!alive) return
      const cur = chatRef.current
      if (!cur.initialized) {
        await loadChatHistory()
        return
      }
      try {
        const qs = new URLSearchParams({
          offset: String(cur.endOffset),
          inode: String(cur.inode),
          after_seq: String(cur.lastSeq),
        })
        const r = await fetch(`${base}/chat/delta?${qs.toString()}`, { cache: 'no-store' })
        const d = (await r.json()) as ChatDeltaResponse
        if (!alive) return
        if (r.status === 404) {
          setDead(d.error || '链接已失效')
          return
        }
        if (d.ok) {
          const el = chatScrollRef.current
          const wasAtBottom =
            !el || el.scrollHeight - el.scrollTop - el.clientHeight < 64
          setChat((prev) => applyDeltaEvents(prev, d))
          if (wasAtBottom && (d.events?.length || d.compacted)) {
            requestAnimationFrame(() => {
              const sEl = chatScrollRef.current
              if (sEl) sEl.scrollTop = sEl.scrollHeight
            })
          }
        }
      } catch {
        /* transient */
      }
    }, POLL_MS)
    return () => {
      alive = false
      clearInterval(iv)
    }
  }, [info, canReadChat, view, base, loadChatHistory])

  const loadOlder = async () => {
    if (loadingOlder || !chat.hasMore || chat.nextBeforeOffset == null) return
    setLoadingOlder(true)
    const el = chatScrollRef.current
    const prevHeight = el?.scrollHeight ?? 0
    const prevTop = el?.scrollTop ?? 0
    try {
      const r = await fetch(
        `${base}/chat?limit=80&before_offset=${encodeURIComponent(String(chat.nextBeforeOffset))}`,
        { cache: 'no-store' },
      )
      const d = (await r.json()) as ChatHistoryResponse
      if (d.ok) {
        setChat((prev) => prependOlderHistory(prev, d))
        requestAnimationFrame(() => {
          const sEl = chatScrollRef.current
          if (sEl) sEl.scrollTop = prevTop + (sEl.scrollHeight - prevHeight)
        })
      }
    } finally {
      setLoadingOlder(false)
    }
  }

  // ---- Terminal screen feed (read-only xterm.js with scrollback) -----------------------------
  useEffect(() => {
    if (!info || !canReadTerminal || view !== 'terminal' || !hostRef.current) return
    const bg =
      getComputedStyle(document.documentElement).getPropertyValue('--term-bg').trim() || '#0a0a0c'
    const term = new Terminal({
      disableStdin: true,
      cursorBlink: false,
      fontSize: 12.5,
      fontFamily: 'Monaco, Menlo, "Cascadia Mono", Consolas, "DejaVu Sans Mono", monospace',
      scrollback: 5000,
      theme: { background: bg },
    })
    term.open(hostRef.current)
    termRef.current = term
    let alive = true
    let last = ''
    const tick = async () => {
      try {
        const r = await fetch(`${base}/read?lines=400`, { cache: 'no-store' })
        const d = await r.json()
        if (!alive) return
        if (r.status === 404) {
          setDead(d.error || '链接已失效')
          return
        }
        if (!d.ok) return
        setTermState(d.state || '')
        if (d.cols && d.rows && (term.cols !== d.cols || term.rows !== d.rows)) {
          term.resize(d.cols, d.rows)
        }
        const out = String(d.output || '')
        if (out !== last) {
          last = out
          term.reset()
          term.write(out.replace(/\r?\n/g, '\r\n'))
        }
      } catch {
        /* transient */
      }
    }
    void tick()
    const iv = setInterval(() => void tick(), POLL_MS)
    return () => {
      alive = false
      clearInterval(iv)
      term.dispose()
      termRef.current = null
    }
  }, [info, canReadTerminal, view, base])

  // ---- Copy as Markdown (one-click Agent/human export) ---------------------------------------
  const copyMarkdown = async () => {
    try {
      const r = await fetch(`${base}/export?format=md`, { cache: 'no-store' })
      if (!r.ok) return
      const text = await r.text()
      const ok = await copyText(text)
      if (ok) {
        setCopiedMd(true)
        setTimeout(() => setCopiedMd(false), 1800)
      }
    } catch {
      /* ignore */
    }
  }

  // ---- Send message (supports multiline prompts!) --------------------------------------------
  const send = async () => {
    const text = msg.trim()
    if (!text || pending) return
    setPending('发送中…')
    try {
      const r = await fetch(`${base}/send`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ message: text, wait: false }),
      })
      const d = await r.json()
      if (!r.ok || !d.ok) throw new Error(d.refused || d.error || 'HTTP ' + r.status)
      setMsg('')
      if (d.job_id) {
        setPending('Agent 处理中…')
        for (let i = 0; i < 400; i++) {
          await new Promise((res) => setTimeout(res, 1500))
          const j = await (
            await fetch(`${base}/job?id=${encodeURIComponent(d.job_id)}`, { cache: 'no-store' })
          ).json()
          if (j.done) {
            setPending(j.agent_state === 'waiting' ? 'Agent 正在等待 Owner 确认' : '')
            return
          }
        }
      }
      setPending('')
    } catch (e) {
      setPending('')
      alert('发送失败：' + (e as Error).message)
    }
  }

  const turns = useMemo(() => groupShareTurns(chat.events), [chat.events])

  if (dead) {
    return (
      <div className="bg-background text-muted-foreground flex h-dvh flex-col items-center justify-center gap-3 p-6 text-sm">
        <BrandMark className="size-8 text-[var(--brand)]" />
        <p>{dead}</p>
      </div>
    )
  }
  if (!info) {
    return (
      <div className="bg-background flex h-dvh items-center justify-center text-muted-foreground">
        <Loader2 className="size-5 animate-spin" />
      </div>
    )
  }

  const liveState = (view === 'chat' ? chat.status : termState) || info.status || ''
  const providerLabel = (chat.provider || info.provider || '').toUpperCase()
  const shareUrl = `${location.origin}${BASE}/s/${token}`
  const apiUrl = `${location.origin}${base}`

  return (
    <div
      className="bg-background text-foreground flex h-dvh flex-col overflow-hidden"
      data-kore-share-session={info.session}
      data-kore-share-mode={info.mode || 'both'}
      data-kore-share-scope={info.scope}
    >
      {/* Unified single-row top header */}
      <header className="border-border/60 bg-background/90 flex shrink-0 flex-wrap items-center gap-2 border-b px-3.5 py-2 backdrop-blur-md">
        <BrandMark className="size-[18px] shrink-0 text-[var(--brand)]" />
        <span className="truncate text-[13.5px] font-semibold">{info.session}</span>
        <span className="text-muted-foreground hidden rounded-full bg-foreground/[0.05] px-2 py-0.5 text-[11px] sm:inline-flex">
          {info.node}
        </span>
        {providerLabel && providerLabel !== 'SHELL' && (
          <span className="rounded-full bg-foreground/[0.06] px-2 py-0.5 font-mono text-[10.5px] text-muted-foreground">
            {providerLabel}
          </span>
        )}
        {liveState && (
          <span className="flex items-center gap-1 text-[11.5px] text-muted-foreground">
            {isSignalState(liveState) && <StatusDot state={liveState} />}
            {STATE_LABEL[liveState] || liveState}
          </span>
        )}

        {canToggle && (
          <div className="ml-1">
            <Segmented<ShareView>
              size="xs"
              ariaLabel="切换视图"
              value={view}
              onChange={setView}
              options={[
                {
                  value: 'chat',
                  label: (
                    <span className="inline-flex items-center gap-1">
                      <MessageSquare className="size-3" />
                      对话
                    </span>
                  ),
                },
                {
                  value: 'terminal',
                  label: (
                    <span className="inline-flex items-center gap-1">
                      <TerminalIcon className="size-3" />
                      终端
                    </span>
                  ),
                },
              ]}
            />
          </div>
        )}

        <div className="ml-auto flex items-center gap-1.5">
          <button
            type="button"
            onClick={() => void copyMarkdown()}
            className="inline-flex h-7 items-center gap-1.5 rounded-full border border-border/60 bg-foreground/[0.03] px-2.5 text-[11.5px] text-muted-foreground transition-colors hover:bg-foreground/[0.08] hover:text-foreground"
            title="复制为 Markdown（可直接贴给其他 Agent）"
          >
            {copiedMd ? (
              <Check className="size-3.5 text-[var(--ok)]" />
            ) : (
              <Copy className="size-3.5" />
            )}
            <span className="hidden sm:inline">{copiedMd ? '已复制 MD' : '复制 MD'}</span>
          </button>

          <Popover>
            <PopoverTrigger asChild>
              <button
                type="button"
                className="inline-flex h-7 items-center gap-1.5 rounded-full border border-border/60 bg-foreground/[0.03] px-2.5 text-[11.5px] text-muted-foreground transition-colors hover:bg-foreground/[0.08] hover:text-foreground"
                title="查看 Agent 可直接调用的接口"
              >
                <Bot className="size-3.5" />
                <span className="hidden sm:inline">Agent 接口</span>
              </button>
            </PopoverTrigger>
            <PopoverContent align="end" className="w-[420px] max-w-[calc(100vw-24px)]">
              <div className="flex min-w-0 flex-col gap-2.5">
                <div className="text-xs font-medium">Agent 友好接口</div>
                <p className="text-[11px] leading-relaxed text-muted-foreground">
                  将分享链接直接发给任意 AI Agent，用 curl 或 HTTP 客户端请求即返回结构化 Markdown / JSON。
                </p>
                <CopyLine label="一键读 Markdown（/s/<token> 自动协商）" text={`curl -s '${shareUrl}'`} />
                <CopyLine label="能力发现 Schema（JSON）" text={`curl -s '${apiUrl}'`} />
                {canReadChat && (
                  <CopyLine
                    label="结构化对话记录（ChatEvent v1 JSON）"
                    text={`curl -s '${apiUrl}/chat?limit=80'`}
                  />
                )}
                {canReadTerminal && (
                  <CopyLine
                    label="纯文本终端画面"
                    text={`curl -s '${apiUrl}/read?ansi=0&format=txt'`}
                  />
                )}
                {info.can_chat && (
                  <CopyLine
                    label="发送消息并等待回复（支持多行）"
                    text={`curl -s -X POST '${apiUrl}/send' -H 'Content-Type: application/json' -d '{"message":"请总结当前进展"}'`}
                  />
                )}
              </div>
            </PopoverContent>
          </Popover>

          <span className="text-muted-foreground hidden text-[11px] md:inline">
            {info.can_chat ? '可对话' : '只读'} · 至{' '}
            {new Date(info.expires_at * 1000).toLocaleString()}
          </span>
        </div>
      </header>

      {/* Main viewport: Chat OR Terminal */}
      <main className="min-h-0 flex-1 overflow-hidden">
        {view === 'chat' && canReadChat ? (
          <div
            ref={chatScrollRef}
            className="bg-chat-canvas h-full overflow-y-auto px-4 py-6 sm:px-6"
          >
            <div className="mx-auto flex w-full max-w-[820px] flex-col gap-5">
              {chat.hasMore && (
                <div className="flex justify-center">
                  <button
                    type="button"
                    disabled={loadingOlder}
                    onClick={() => void loadOlder()}
                    className="inline-flex items-center gap-1.5 rounded-full border border-border/60 bg-background/60 px-3 py-1 text-xs text-muted-foreground transition-colors hover:text-foreground disabled:opacity-50"
                  >
                    {loadingOlder ? (
                      <Loader2 className="size-3.5 animate-spin" />
                    ) : (
                      <ChevronUp className="size-3.5" />
                    )}
                    加载更早消息
                  </button>
                </div>
              )}

              {!chat.initialized ? (
                <div className="flex items-center justify-center py-20 text-xs text-muted-foreground">
                  <Loader2 className="mr-2 size-4 animate-spin" />
                  正在加载对话…
                </div>
              ) : turns.length === 0 ? (
                <div className="flex flex-col items-center justify-center gap-2 py-20 text-center text-xs text-muted-foreground">
                  <MessageSquare className="size-6 opacity-40" />
                  <p>
                    {chat.transcriptBound === false
                      ? '当前会话尚未绑定活跃对话记录'
                      : '暂无对话内容'}
                  </p>
                  {canReadTerminal && (
                    <button
                      type="button"
                      onClick={() => setView('terminal')}
                      className="mt-1 rounded-full border border-border/60 px-3 py-1 text-xs text-foreground transition-colors hover:bg-foreground/[0.06]"
                    >
                      切换到终端查看
                    </button>
                  )}
                </div>
              ) : (
                turns.map((turn) => {
                  if (turn.kind === 'user') {
                    return (
                      <article
                        key={turn.id}
                        data-role="user"
                        className="flex justify-end"
                      >
                        <div className="bg-chat-user-bg text-chat-foreground max-w-[85%] rounded-2xl px-4 py-2.5 text-[14px] leading-relaxed whitespace-pre-wrap break-words">
                          {turn.text}
                        </div>
                      </article>
                    )
                  }
                  if (turn.kind === 'agent_mail') {
                    return (
                      <article key={turn.id} data-role="agent_message">
                        <AgentMessageRow event={turn.event} />
                      </article>
                    )
                  }
                  return (
                    <article
                      key={turn.id}
                      data-role="assistant"
                      className="flex min-w-0 flex-col gap-2.5"
                    >
                      {turn.pieces.map((p) => {
                        if (p.kind === 'thinking') {
                          return <ThinkingBlock key={p.id} text={p.text} />
                        }
                        if (p.kind === 'text') {
                          return <MarkdownMessage key={p.id} content={p.text} />
                        }
                        if (p.kind === 'tool_single') {
                          return (
                            <ToolCallCard
                              key={p.id}
                              start={p.tool}
                              result={chat.toolResults[p.tool.tool_id]}
                            />
                          )
                        }
                        return (
                          <ToolCallGroup
                            key={p.id}
                            tools={p.tools}
                            toolResults={chat.toolResults}
                          />
                        )
                      })}
                      {turn.fileChanges.length > 0 && (
                        <TurnDiffRollup changes={turn.fileChanges} />
                      )}
                    </article>
                  )
                })
              )}
            </div>
          </div>
        ) : (
          <div className="h-full overflow-auto bg-[var(--term-bg)] p-2.5">
            <div ref={hostRef} />
          </div>
        )}
      </main>

      {/* Optional interactive chat bar (when scope === 'chat') */}
      {info.can_chat && (
        <footer className="border-border/60 bg-background shrink-0 border-t px-3.5 py-2.5">
          <div className="mx-auto flex w-full max-w-[820px] flex-col gap-1.5">
            <div className="flex items-end gap-2">
              <textarea
                rows={1}
                value={msg}
                onChange={(e) => setMsg(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' && !e.shiftKey && !e.nativeEvent.isComposing) {
                    e.preventDefault()
                    void send()
                  }
                }}
                disabled={!!pending}
                placeholder="给这个会话中的 Agent 发消息（Enter 发送 · Shift+Enter 换行）"
                className={cn(
                  'bg-secondary/80 max-h-[180px] min-h-[38px] min-w-0 flex-1 resize-y rounded-xl border border-border/60 px-3.5 py-2 text-sm outline-none focus:ring-1 focus:ring-[var(--ring)]',
                )}
              />
              <button
                type="button"
                onClick={() => void send()}
                disabled={!!pending || !msg.trim()}
                aria-label="发送"
                className="flex size-9 shrink-0 items-center justify-center rounded-xl bg-[var(--brand)] text-white transition-opacity disabled:opacity-40"
              >
                {pending ? (
                  <Loader2 className="size-4 animate-spin" />
                ) : (
                  <SendHorizontal className="size-4" />
                )}
              </button>
            </div>
            {pending && <div className="text-muted-foreground text-xs">{pending}</div>}
          </div>
        </footer>
      )}
    </div>
  )
}
