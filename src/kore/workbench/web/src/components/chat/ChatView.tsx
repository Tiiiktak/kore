import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'
import {
  AlertTriangle,
  ArrowDown,
  ArrowRightLeft,
  Brain,
  Check,
  ChevronUp,
  Clock,
  Copy,
  GitFork,
  Loader2,
  MessageSquare,
  PencilLine,
  RotateCw,
  SendHorizontal,
  ShieldAlert,
  SlidersHorizontal,
  Terminal,
  Trash2,
  Wrench,
} from 'lucide-react'
import { toast } from 'sonner'
import type { ChatEvent, ToolStartEvent } from '@/lib/chat/events'
import {
  chatKey,
  commitDelta,
  commitHistory,
  commitOlderHistory,
  commitPermissionResolved,
  getChatSession,
  patchChatSession,
  setDraft,
  setPendingText,
  setScrollState,
  useChatSession,
} from '@/lib/chat/store'
import {
  cancelChatTurn,
  fetchChatDelta,
  fetchChatHistory,
  handoffSession,
  respondChatPermission,
  sendChatMessage,
  setChatPrefix,
  subscribeChat,
} from '@/lib/chat/transport'
import { sessionPrefKey, setSessionPref, useSessionPref } from '@/lib/session-prefs'
import { useRosterCtx } from '@/lib/roster-context'
import { copyText } from '@/lib/clipboard'
import { cn } from '@/lib/utils'
import { Button } from '@/components/ui/button'
import { Hint } from '@/components/Hint'
import {
  DropdownMenu,
  DropdownMenuCheckboxItem,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'
import { MarkdownMessage } from './MarkdownMessage'
import { ThinkingBlock } from './ThinkingBlock'
import { ToolCallCard, ToolCallGroup } from './ToolCallCard'
import { DiffCard } from './DiffCard'
import { PermissionCard } from './PermissionCard'
import { ChatComposer } from './ChatComposer'

export interface ChatViewProps {
  nodeIp: string
  name: string
  writable: boolean
  provider?: string
  runtime?: string
  pane?: string
  active: boolean
  visible?: boolean
  onSwitchToTerminal: () => void
  onHandoffComplete?: (newName: string) => void
}

const PROVIDER_META: Record<string, { label: string; cls: string }> = {
  claude: { label: 'Claude', cls: 'bg-[var(--claude)]/15 text-[var(--claude)]' },
  agy: { label: 'Antigravity', cls: 'bg-[var(--brand-bg)] text-[var(--brand)]' },
  codex: { label: 'Codex', cls: 'bg-[var(--ok-bg)] text-[var(--ok)]' },
  shell: { label: 'Shell', cls: 'bg-muted text-muted-foreground' },
}

const RUNTIME_META: Record<string, { label: string }> = {
  structured: { label: '原生对话' },
  tmux: { label: 'tmux' },
  'native-pty': { label: 'PTY' },
}

function fmtTokens(n: number): string {
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(1)}M`
  if (n >= 1_000) return `${(n / 1_000).toFixed(1)}k`
  return String(n)
}

function fmtTime(ts: number): string {
  if (!ts) return ''
  const d = new Date(ts * 1000)
  return `${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`
}

type RenderGroup =
  | { kind: 'user'; key: string; ts: number; text: string; attachments?: Array<Record<string, unknown>> }
  | { kind: 'assistant'; key: string; ts: number; events: ChatEvent[] }

function groupEventsIntoTurns(events: ChatEvent[], toolStartIds: Set<string>): RenderGroup[] {
  const groups: RenderGroup[] = []
  let currentAssistant: { kind: 'assistant'; key: string; ts: number; events: ChatEvent[] } | null = null

  const flushAssistant = () => {
    if (currentAssistant && currentAssistant.events.length > 0) {
      groups.push(currentAssistant)
    }
    currentAssistant = null
  }

  for (const ev of events) {
    if (ev.type === 'usage' || ev.type === 'status' || ev.type === 'turn_end') {
      continue
    }
    if (ev.type === 'tool_result' && ev.tool_id && toolStartIds.has(ev.tool_id)) {
      // Paired directly into its ToolStartEvent card
      continue
    }
    if (ev.type === 'user_message') {
      flushAssistant()
      groups.push({
        kind: 'user',
        key: ev.id,
        ts: ev.ts,
        text: ev.text,
        attachments: ev.attachments,
      })
      continue
    }
    if (!currentAssistant) {
      currentAssistant = { kind: 'assistant', key: ev.id, ts: ev.ts, events: [] }
    }
    currentAssistant.events.push(ev)
  }

  flushAssistant()
  return groups
}

type AssistantItem =
  | { kind: 'event'; event: ChatEvent }
  | { kind: 'tool_group'; key: string; tools: ToolStartEvent[] }

function groupConsecutiveTools(events: ChatEvent[]): AssistantItem[] {
  const items: AssistantItem[] = []
  let run: ToolStartEvent[] = []

  const flushTools = () => {
    if (run.length === 1) {
      items.push({ kind: 'event', event: run[0] })
    } else if (run.length >= 2) {
      items.push({ kind: 'tool_group', key: `tg:${run[0].id}`, tools: run })
    }
    run = []
  }

  for (const ev of events) {
    if (ev.type === 'tool_start') {
      run.push(ev)
    } else {
      flushTools()
      items.push({ kind: 'event', event: ev })
    }
  }
  flushTools()
  return items
}

function CopyMessageButton({ text }: { text: string }) {
  const [copied, setCopied] = useState(false)
  const onCopy = async () => {
    const ok = await copyText(text)
    if (ok) {
      setCopied(true)
      setTimeout(() => setCopied(false), 1400)
    }
  }
  return (
    <button
      type="button"
      onClick={onCopy}
      aria-label="复制回复"
      title="复制回复"
      className="text-muted-foreground hover:bg-muted hover:text-foreground inline-flex items-center gap-1 rounded px-1.5 py-0.5 text-[11px] opacity-0 transition-opacity group-hover/msg:opacity-100 touch:opacity-100"
    >
      {copied ? <Check className="size-3 text-[var(--ok)]" /> : <Copy className="size-3" />}
      <span>{copied ? '已复制' : '复制'}</span>
    </button>
  )
}

export function ChatView({
  nodeIp,
  name,
  writable,
  provider: propProvider,
  runtime: propRuntime,
  pane,
  active: _active,
  visible = true,
  onSwitchToTerminal,
  onHandoffComplete,
}: ChatViewProps) {
  const key = chatKey(nodeIp, name)
  const prefKey = sessionPrefKey(nodeIp, name)
  const session = useChatSession(key)
  const prefs = useSessionPref(prefKey)
  const { roster } = useRosterCtx()

  const scrollRef = useRef<HTMLDivElement>(null)
  const contentRef = useRef<HTMLDivElement>(null)
  const stickBottomRef = useRef(true)
  const visibleRef = useRef(visible)
  const prevVisibleRef = useRef(visible)
  const prevLoadingRef = useRef(session.loading)
  const snappedKeyRef = useRef<string | null>(null)

  const showScrollBtn = !session.pinnedBottom
  const [cancelling, setCancelling] = useState(false)
  const [handoffing, setHandoffing] = useState(false)
  const [resolvingReqId, setResolvingReqId] = useState<string | null>(null)
  const [draftActionBusy, setDraftActionBusy] = useState<'send' | 'pull' | 'clear' | null>(null)
  const [promptSubmitting, setPromptSubmitting] = useState(false)

  useLayoutEffect(() => {
    visibleRef.current = visible
  }, [visible])

  // Keep transport prefix aligned with live roster
  useEffect(() => {
    if (roster?.prefix) setChatPrefix(roster.prefix)
  }, [roster?.prefix])

  const loadInitialHistory = useCallback(
    async (forceSpinner = false) => {
      const cur = getChatSession(key)
      if (forceSpinner || cur.events.length === 0) {
        patchChatSession(key, { loading: true, error: null })
      }
      try {
        const resp = await fetchChatHistory(nodeIp, name, { limit: 80, pane })
        commitHistory(key, resp)
      } catch (err) {
        patchChatSession(key, {
          loading: false,
          error: err instanceof Error ? err.message : String(err),
        })
      }
    },
    [key, nodeIp, name, pane],
  )

  // Fetch initial history only on first-ever load; cached sessions catch up via lightweight delta
  useEffect(() => {
    snappedKeyRef.current = null
    const cur = getChatSession(key)
    stickBottomRef.current = cur.pinnedBottom

    if (cur.initialized && (cur.events.length > 0 || cur.endOffset > 0)) {
      let cancelled = false
      fetchChatDelta(nodeIp, name, {
        offset: cur.endOffset,
        inode: cur.inode,
        after_seq: cur.lastSeq,
        pane,
      })
        .then((delta) => {
          if (!cancelled && delta.ok) commitDelta(key, delta)
        })
        .catch(() => {
          /* live subscription will retry */
        })
      return () => {
        cancelled = true
      }
    }
    void loadInitialHistory(false)
    return undefined
  }, [key, nodeIp, name, pane, loadInitialHistory])

  // Real-time delta subscription while ChatView is visible
  useEffect(() => {
    if (!visible) return
    const unsub = subscribeChat(
      key,
      {
        nodeIp,
        name,
        pane,
        getCursor: () => {
          const s = getChatSession(key)
          return {
            offset: s.endOffset,
            inode: s.inode,
            afterSeq: s.lastSeq,
            busy: s.status === 'busy' || !!s.spinner || s.sending || !!s.pendingText,
          }
        },
      },
      (delta) => {
        commitDelta(key, delta)
      },
    )
    return unsub
  }, [visible, key, nodeIp, name, pane])

  // Keep pinned to bottom whenever inner content or scroll viewport resizes (Markdown tables, code blocks, streaming tokens, tool cards)
  useEffect(() => {
    const contentEl = contentRef.current
    const scrollEl = scrollRef.current
    if (!contentEl && !scrollEl) return
    const ro = new ResizeObserver(() => {
      const el = scrollRef.current
      if (!el || !visibleRef.current || !stickBottomRef.current || el.clientHeight === 0) return
      el.scrollTop = el.scrollHeight
    })
    if (contentEl) ro.observe(contentEl)
    if (scrollEl) ro.observe(scrollEl)
    return () => ro.disconnect()
  }, [key])

  // Restore scroll position & catch up via lightweight delta when returning from Terminal view (visible: false -> true)
  useEffect(() => {
    const wasVisible = prevVisibleRef.current
    prevVisibleRef.current = visible
    if (!visible || wasVisible) return

    const cur = getChatSession(key)
    const el = scrollRef.current
    let rafId = 0
    if (el) {
      if (cur.pinnedBottom) {
        stickBottomRef.current = true
        rafId = requestAnimationFrame(() => {
          const s = scrollRef.current
          if (s && visibleRef.current && stickBottomRef.current) {
            s.scrollTop = s.scrollHeight
          }
        })
      } else if (cur.scrollTop !== null) {
        stickBottomRef.current = false
        el.scrollTop = cur.scrollTop
      }
    }

    let cancelled = false
    if (cur.initialized) {
      fetchChatDelta(nodeIp, name, {
        offset: cur.endOffset,
        inode: cur.inode,
        after_seq: cur.lastSeq,
        pane,
      })
        .then((delta) => {
          if (!cancelled && delta.ok) commitDelta(key, delta)
        })
        .catch(() => {
          /* live subscription will retry */
        })
    }
    return () => {
      cancelled = true
      if (rafId) cancelAnimationFrame(rafId)
    }
  }, [visible, key, nodeIp, name, pane])

  // Snap cleanly to bottom on first load completion (double rAF so Markdown/layout paint settles) or restore cached scroll
  useEffect(() => {
    const wasLoading = prevLoadingRef.current
    prevLoadingRef.current = session.loading
    if (!visible || session.loading || !session.initialized) return

    const finishedLoading = wasLoading && !session.loading
    const firstSnapForKey = snappedKeyRef.current !== key
    if (!finishedLoading && !firstSnapForKey) return
    snappedKeyRef.current = key

    const el = scrollRef.current
    if (!el) return

    if (session.pinnedBottom) {
      stickBottomRef.current = true
      let raf2 = 0
      const raf1 = requestAnimationFrame(() => {
        raf2 = requestAnimationFrame(() => {
          const s = scrollRef.current
          if (s && visibleRef.current && stickBottomRef.current) {
            s.scrollTop = s.scrollHeight
          }
        })
      })
      return () => {
        cancelAnimationFrame(raf1)
        if (raf2) cancelAnimationFrame(raf2)
      }
    }

    if (session.scrollTop !== null) {
      stickBottomRef.current = false
      el.scrollTop = session.scrollTop
    }
    return undefined
  }, [key, visible, session.loading, session.initialized, session.pinnedBottom, session.scrollTop])

  // Auto-scroll on incoming events or live spinner updates when pinned near bottom
  const lastEventSig = useMemo(() => {
    const len = session.events.length
    const spinSig = session.spinner ? `${session.spinner.verb}:${session.spinner.meta || ''}` : ''
    if (len === 0) return `0:${session.pendingText || ''}:${spinSig}`
    const last = session.events[len - 1]
    const textLen =
      'text' in last && typeof last.text === 'string' ? last.text.length : 0
    return `${len}:${last.id}:${textLen}:${session.pendingText || ''}:${spinSig}`
  }, [session.events, session.pendingText, session.spinner])

  useEffect(() => {
    const el = scrollRef.current
    if (!el || !visible || !stickBottomRef.current) return
    el.scrollTop = el.scrollHeight
  }, [lastEventSig, visible])

  const handleScroll = () => {
    const el = scrollRef.current
    if (!el || !visible || session.loading || el.clientHeight === 0) return
    const dist = el.scrollHeight - el.scrollTop - el.clientHeight
    const nearBottom = dist < 72
    stickBottomRef.current = nearBottom
    setScrollState(key, el.scrollTop, nearBottom)
  }

  const scrollToBottom = () => {
    const el = scrollRef.current
    if (!el) return
    stickBottomRef.current = true
    setScrollState(key, el.scrollHeight, true)
    el.scrollTo({ top: el.scrollHeight, behavior: 'smooth' })
  }

  const loadOlder = async () => {
    if (session.loadingMore || !session.hasMore || session.nextBeforeOffset === null) return
    const el = scrollRef.current
    const prevHeight = el ? el.scrollHeight : 0
    const prevTop = el ? el.scrollTop : 0
    patchChatSession(key, { loadingMore: true })
    try {
      const resp = await fetchChatHistory(nodeIp, name, {
        limit: 80,
        before_offset: session.nextBeforeOffset,
        pane,
      })
      commitOlderHistory(key, resp)
      requestAnimationFrame(() => {
        if (!el) return
        const deltaH = el.scrollHeight - prevHeight
        if (deltaH > 0) {
          el.scrollTop = prevTop + deltaH
          const dist = el.scrollHeight - el.scrollTop - el.clientHeight
          setScrollState(key, el.scrollTop, dist < 72)
        }
      })
    } catch (err) {
      patchChatSession(key, { loadingMore: false })
      toast.error('加载更早消息失败', {
        description: err instanceof Error ? err.message : String(err),
      })
    }
  }

  const handleSend = async (text: string) => {
    setDraft(key, '')
    setPendingText(key, text)
    patchChatSession(key, { sending: true, error: null })
    stickBottomRef.current = true
    setScrollState(key, scrollRef.current?.scrollHeight ?? null, true)
    try {
      await sendChatMessage(nodeIp, name, text, pane)
      patchChatSession(key, { sending: false, status: 'busy' })
    } catch (err) {
      // Restore draft on send failure so user never loses typed text
      setDraft(key, text)
      setPendingText(key, null)
      patchChatSession(key, { sending: false })
      toast.error('发送失败', {
        description: err instanceof Error ? err.message : String(err),
      })
    }
  }

  const handleSendTerminalDraft = async () => {
    if (draftActionBusy || !writable) return
    setDraftActionBusy('send')
    try {
      await respondChatPermission(nodeIp, name, 'tmux-draft', 'allow', 'send-draft')
      patchChatSession(key, { terminalDraft: '', status: 'busy' })
    } catch (err) {
      toast.error('发送终端草稿失败', {
        description: err instanceof Error ? err.message : String(err),
      })
    } finally {
      setDraftActionBusy(null)
    }
  }

  const handlePullTerminalDraft = async () => {
    if (draftActionBusy || !writable) return
    const text = session.terminalDraft
    setDraftActionBusy('pull')
    try {
      const merged = session.draft.trim() ? `${session.draft}\n${text}` : text
      setDraft(key, merged)
      await respondChatPermission(nodeIp, name, 'tmux-draft', 'deny', 'clear-draft')
      patchChatSession(key, { terminalDraft: '' })
    } catch (err) {
      toast.error('清空终端输入框失败', {
        description: err instanceof Error ? err.message : String(err),
      })
    } finally {
      setDraftActionBusy(null)
    }
  }

  const handleClearTerminalDraft = async () => {
    if (draftActionBusy || !writable) return
    setDraftActionBusy('clear')
    try {
      await respondChatPermission(nodeIp, name, 'tmux-draft', 'deny', 'clear-draft')
      patchChatSession(key, { terminalDraft: '' })
    } catch (err) {
      toast.error('清空终端草稿失败', {
        description: err instanceof Error ? err.message : String(err),
      })
    } finally {
      setDraftActionBusy(null)
    }
  }

  const handlePromptScreenOption = async (decision: string, optionId: string) => {
    if (promptSubmitting || !writable) return
    setPromptSubmitting(true)
    try {
      await respondChatPermission(nodeIp, name, 'tmux-screen', decision, optionId)
      patchChatSession(key, { promptScreen: null })
    } catch (err) {
      toast.error('终端交互响应失败', {
        description: err instanceof Error ? err.message : String(err),
      })
    } finally {
      setPromptSubmitting(false)
    }
  }

  const handleCancel = async () => {
    if (cancelling) return
    setCancelling(true)
    try {
      await cancelChatTurn(nodeIp, name)
      toast('已发送中断信号')
    } catch (err) {
      toast.error('停止失败', {
        description: err instanceof Error ? err.message : String(err),
      })
    } finally {
      setCancelling(false)
    }
  }

  const handlePermission = async (requestId: string, decision: string, optionId?: string) => {
    setResolvingReqId(requestId)
    try {
      await respondChatPermission(nodeIp, name, requestId, decision, optionId)
      commitPermissionResolved(key, requestId, decision)
    } catch (err) {
      toast.error('权限响应失败', {
        description: err instanceof Error ? err.message : String(err),
      })
    } finally {
      setResolvingReqId(null)
    }
  }

  const handleHandoff = async (targetRuntime: 'structured' | 'tmux', mode: 'resume' | 'fork') => {
    if (handoffing) return
    setHandoffing(true)
    try {
      const res = await handoffSession(nodeIp, name, targetRuntime, mode)
      const label =
        targetRuntime === 'tmux'
          ? '已交接到终端会话'
          : mode === 'fork'
            ? '已 Fork 原生对话会话'
            : '已切换为原生对话会话'
      toast.success(label, { description: res.name || name })
      if (res.name && onHandoffComplete) {
        onHandoffComplete(res.name)
      } else if (targetRuntime === 'tmux') {
        onSwitchToTerminal()
      } else {
        loadInitialHistory(false)
      }
    } catch (err) {
      toast.error('会话交接失败', {
        description: err instanceof Error ? err.message : String(err),
      })
    } finally {
      setHandoffing(false)
    }
  }

  const rosterSession = useMemo(
    () => roster?.sessions?.find((s) => s.node_ip === nodeIp && s.name === name),
    [roster?.sessions, nodeIp, name],
  )

  const effectiveProvider = (session.provider || propProvider || '').toLowerCase()
  const effectiveRuntime = (session.runtime || propRuntime || 'tmux').toLowerCase()
  const providerInfo = PROVIDER_META[effectiveProvider] ??
    (effectiveProvider ? { label: effectiveProvider, cls: 'bg-muted text-muted-foreground' } : null)
  const runtimeInfo = RUNTIME_META[effectiveRuntime] ??
    (effectiveRuntime ? { label: effectiveRuntime } : null)

  const canHandoff =
    writable &&
    (effectiveProvider === 'claude' || effectiveProvider === 'agy' || effectiveProvider === 'codex')

  const hasTmuxPrompt = Boolean(
    session.promptScreen &&
      ((session.promptScreen.opts && session.promptScreen.opts.length > 0) ||
        session.promptScreen.setup),
  )

  const effectiveStatus = useMemo(() => {
    if (session.sending) return 'busy'
    if (hasTmuxPrompt) return 'waiting'
    if (session.spinner) return 'busy'
    if (session.status === 'idle') return 'idle'
    if (session.status === 'waiting') return 'waiting'
    if (session.status === 'busy') {
      if (effectiveRuntime === 'tmux' && !session.pendingText && rosterSession?.state === 'idle') {
        return 'idle'
      }
      return 'busy'
    }
    if (effectiveRuntime === 'tmux' && rosterSession?.state) {
      if (rosterSession.state === 'waiting') return 'waiting'
      if (rosterSession.state === 'busy') return 'busy'
    }
    return 'idle'
  }, [
    session.sending,
    hasTmuxPrompt,
    session.spinner,
    session.status,
    session.pendingText,
    effectiveRuntime,
    rosterSession?.state,
  ])

  const isBusy = effectiveStatus === 'busy'
  const isWaiting = effectiveStatus === 'waiting'

  const trimmedTerminalDraft = session.terminalDraft.trim()
  const showTerminalDraft = trimmedTerminalDraft.length > 0 && !isBusy
  const terminalDraftPreview = useMemo(() => {
    const singleLine = trimmedTerminalDraft.replace(/\s+/g, ' ')
    return singleLine.length > 72 ? `${singleLine.slice(0, 72)}…` : singleLine
  }, [trimmedTerminalDraft])

  const toolStartIds = useMemo(() => {
    const ids = new Set<string>()
    for (const ev of session.events) {
      if (ev.type === 'tool_start' && ev.tool_id) ids.add(ev.tool_id)
    }
    return ids
  }, [session.events])

  const groups = useMemo(
    () => groupEventsIntoTurns(session.events, toolStartIds),
    [session.events, toolStartIds],
  )

  const lastUserGroupIdx = useMemo(() => {
    for (let i = groups.length - 1; i >= 0; i--) {
      if (groups[i].kind === 'user') return i
    }
    return -1
  }, [groups])

  const totalTokens = session.usage.inputTokens + session.usage.outputTokens
  const isEmptyUnbound =
    !session.loading &&
    groups.length === 0 &&
    !session.pendingText &&
    (effectiveProvider === 'shell' || session.transcriptBound === false)

  return (
    <div className="bg-background absolute inset-0 flex min-w-0 flex-col overflow-hidden">
      {/* Top info bar */}
      <div className="bg-card flex h-9 shrink-0 items-center gap-2 border-b border-border px-3">
        {/* Live status dot */}
        <span
          className={cn(
            'relative inline-block size-2 shrink-0 rounded-full',
            isBusy && 'bg-[var(--st-busy)] text-[var(--st-busy)] kore-pulse',
            isWaiting && 'bg-[var(--st-waiting)] kore-blink',
            !isBusy && !isWaiting && 'bg-[var(--st-idle)]',
          )}
          title={session.statusDetail || (isBusy ? '运行中' : isWaiting ? '等待确认' : '空闲')}
        />

        {providerInfo && (
          <span className={cn('shrink-0 rounded-full px-2 py-0.5 text-[11px] font-medium', providerInfo.cls)}>
            {providerInfo.label}
          </span>
        )}
        {runtimeInfo && (
          <span className="bg-muted text-muted-foreground shrink-0 rounded-full px-2 py-0.5 text-[11px]">
            {runtimeInfo.label}
          </span>
        )}
        {session.contextPct != null && (
          <span
            className={cn(
              'shrink-0 rounded-full px-2 py-0.5 font-mono text-[11px] tabular-nums',
              session.contextPct >= 85
                ? 'bg-[var(--warn-bg)] text-[var(--warn)]'
                : 'bg-muted text-muted-foreground',
            )}
            title={`上下文占用 ${session.contextPct}%`}
          >
            {session.contextPct}% ctx
          </span>
        )}
        {session.permissionMode && (
          <span
            className="bg-muted text-muted-foreground hidden max-w-28 shrink-0 truncate rounded-full px-2 py-0.5 text-[11px] sm:inline-flex"
            title={`权限模式: ${session.permissionMode}`}
          >
            {session.permissionMode}
          </span>
        )}
        {session.away?.cmd && (
          <span
            className="bg-[var(--warn-bg)] text-[var(--warn)] hidden max-w-28 shrink-0 truncate rounded-full px-2 py-0.5 font-mono text-[11px] md:inline-flex"
            title={`终端前台运行: ${session.away.cmd}`}
          >
            {session.away.cmd}
          </span>
        )}

        {totalTokens > 0 && (
          <span
            className="text-muted-foreground hidden shrink-0 font-mono text-[11px] tabular-nums sm:inline-flex items-center gap-1"
            title={`输入 ${session.usage.inputTokens.toLocaleString()} / 输出 ${session.usage.outputTokens.toLocaleString()}${
              session.usage.cacheReadTokens
                ? ` / 缓存读取 ${session.usage.cacheReadTokens.toLocaleString()}`
                : ''
            }${session.usage.model ? ` · ${session.usage.model}` : ''}`}
          >
            <span>
              in {fmtTokens(session.usage.inputTokens)} / out {fmtTokens(session.usage.outputTokens)}
            </span>
            {session.usage.hasCost && (
              <span className="text-muted-foreground/80">
                · ${session.usage.costUsd.toFixed(3)}
              </span>
            )}
          </span>
        )}

        <div className="ml-auto flex shrink-0 items-center gap-1">
          {session.hasMore && (
            <button
              type="button"
              onClick={loadOlder}
              disabled={session.loadingMore}
              className="text-muted-foreground hover:bg-accent hover:text-foreground inline-flex h-6 items-center gap-1 rounded-md px-2 text-[11px] transition-colors disabled:opacity-50"
            >
              {session.loadingMore ? (
                <Loader2 className="size-3 animate-spin" />
              ) : (
                <ChevronUp className="size-3" />
              )}
              <span>更早消息</span>
            </button>
          )}

          {canHandoff && (
            <DropdownMenu>
              <Hint label="会话交接">
                <DropdownMenuTrigger asChild>
                  <button
                    type="button"
                    disabled={handoffing}
                    aria-label="会话交接"
                    className="text-muted-foreground hover:bg-accent hover:text-foreground inline-flex h-6 items-center gap-1 rounded-md px-2 text-[11px] transition-colors disabled:opacity-50"
                  >
                    {handoffing ? (
                      <Loader2 className="size-3.5 animate-spin" />
                    ) : (
                      <ArrowRightLeft className="size-3.5" />
                    )}
                    <span className="hidden sm:inline">交接</span>
                  </button>
                </DropdownMenuTrigger>
              </Hint>
              <DropdownMenuContent align="end" className="w-48">
                <DropdownMenuLabel>运行时交接</DropdownMenuLabel>
                <DropdownMenuSeparator />
                {effectiveRuntime !== 'structured' && (
                  <DropdownMenuItem onSelect={() => handleHandoff('structured', 'resume')}>
                    <MessageSquare className="size-3.5" />
                    <span>继续为原生对话</span>
                  </DropdownMenuItem>
                )}
                <DropdownMenuItem onSelect={() => handleHandoff('structured', 'fork')}>
                  <GitFork className="size-3.5" />
                  <span>Fork 原生对话</span>
                </DropdownMenuItem>
                {effectiveRuntime === 'structured' && (
                  <DropdownMenuItem onSelect={() => handleHandoff('tmux', 'resume')}>
                    <Terminal className="size-3.5" />
                    <span>交接到终端</span>
                  </DropdownMenuItem>
                )}
              </DropdownMenuContent>
            </DropdownMenu>
          )}

          {/* Per-session chat display preferences */}
          <DropdownMenu>
            <Hint label="对话显示选项">
              <DropdownMenuTrigger asChild>
                <button
                  type="button"
                  aria-label="对话显示选项"
                  className="text-muted-foreground hover:bg-accent hover:text-foreground flex size-6 items-center justify-center rounded-md transition-colors"
                >
                  <SlidersHorizontal className="size-3.5" />
                </button>
              </DropdownMenuTrigger>
            </Hint>
            <DropdownMenuContent align="end" className="w-44">
              <DropdownMenuLabel>显示偏好</DropdownMenuLabel>
              <DropdownMenuSeparator />
              <DropdownMenuCheckboxItem
                checked={!!prefs.showThinking}
                onCheckedChange={(v) => setSessionPref(prefKey, { showThinking: !!v })}
              >
                <Brain className="size-3.5" />
                <span>默认展开思考</span>
              </DropdownMenuCheckboxItem>
              <DropdownMenuCheckboxItem
                checked={!!prefs.autoExpandTools}
                onCheckedChange={(v) => setSessionPref(prefKey, { autoExpandTools: !!v })}
              >
                <Wrench className="size-3.5" />
                <span>自动展开工具</span>
              </DropdownMenuCheckboxItem>
            </DropdownMenuContent>
          </DropdownMenu>

          <Hint label="刷新对话">
            <button
              type="button"
              onClick={() => loadInitialHistory(true)}
              aria-label="刷新对话"
              className="text-muted-foreground hover:bg-accent hover:text-foreground flex size-6 items-center justify-center rounded-md transition-colors"
            >
              <RotateCw className={cn('size-3.5', session.loading && 'animate-spin')} />
            </button>
          </Hint>
        </div>
      </div>

      {/* Message stream */}
      <div className="relative min-h-0 flex-1">
        <div
          ref={scrollRef}
          onScroll={handleScroll}
          className="absolute inset-0 overflow-y-auto px-3 py-4 sm:px-5"
        >
          <div ref={contentRef} className="mx-auto flex max-w-3xl flex-col gap-4">
            {/* Load older button at top of stream */}
            {session.hasMore && (
              <div className="flex justify-center">
                <Button
                  type="button"
                  variant="outline"
                  size="sm"
                  disabled={session.loadingMore}
                  onClick={loadOlder}
                  className="h-7 rounded-full px-3 text-xs"
                >
                  {session.loadingMore ? (
                    <>
                      <Loader2 className="mr-1.5 size-3 animate-spin" />
                      加载中…
                    </>
                  ) : (
                    <>
                      <ChevronUp className="mr-1 size-3.5" />
                      加载更早消息
                    </>
                  )}
                </Button>
              </div>
            )}

            {/* Fetch error banner */}
            {session.error && (
              <div className="bg-[var(--bad-bg)] text-[var(--bad)] flex items-start gap-2 rounded-xl border border-border px-3.5 py-2.5 text-xs">
                <AlertTriangle className="mt-0.5 size-4 shrink-0" />
                <div className="min-w-0 flex-1">
                  <div className="font-medium">加载对话时出错</div>
                  <div className="mt-0.5 opacity-90 break-words">{session.error}</div>
                </div>
                <button
                  type="button"
                  onClick={() => loadInitialHistory(true)}
                  className="shrink-0 rounded px-2 py-1 font-medium underline hover:opacity-80"
                >
                  重试
                </button>
              </div>
            )}

            {/* Initial loading skeleton */}
            {session.loading && groups.length === 0 && (
              <div className="text-muted-foreground flex flex-col items-center justify-center gap-2 py-16 text-xs">
                <Loader2 className="size-5 animate-spin" />
                <span>正在加载对话记录…</span>
              </div>
            )}

            {/* Unlinked / plain shell empty state */}
            {isEmptyUnbound && !session.error && (
              <div className="mx-auto my-12 flex max-w-md flex-col items-center rounded-2xl border border-border bg-card px-6 py-8 text-center">
                <div className="bg-muted text-muted-foreground mb-3 flex size-10 items-center justify-center rounded-xl">
                  <Terminal className="size-5" />
                </div>
                <h3 className="text-foreground text-sm font-semibold">
                  {effectiveProvider === 'shell'
                    ? '当前是普通 Shell 会话'
                    : '暂未关联到结构化对话记录'}
                </h3>
                <p className="text-muted-foreground mt-1.5 text-xs leading-relaxed">
                  {effectiveProvider === 'shell'
                    ? '普通终端会话没有结构化对话流，你可以直接切回终端视图进行操作。'
                    : 'Agent 可能尚未开始第一轮对话，或当前会话的 transcript 尚未绑定。你可以切到终端视图查看实时画面，或直接在此发送第一条消息。'}
                </p>
                <div className="mt-4 flex flex-wrap items-center justify-center gap-2">
                  <Button
                    type="button"
                    size="sm"
                    onClick={onSwitchToTerminal}
                    className="gap-1.5"
                  >
                    <Terminal className="size-3.5" />
                    切换到终端视图
                  </Button>
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    onClick={() => loadInitialHistory(true)}
                  >
                    刷新检测
                  </Button>
                </div>
              </div>
            )}

            {/* Bound but brand-new empty session */}
            {!session.loading &&
              !isEmptyUnbound &&
              !session.error &&
              groups.length === 0 &&
              !session.pendingText && (
                <div className="text-muted-foreground mx-auto my-14 flex max-w-sm flex-col items-center text-center">
                  <MessageSquare className="mb-2.5 size-7 opacity-40" />
                  <p className="text-foreground text-sm font-medium">开始新对话</p>
                  <p className="mt-1 text-xs leading-relaxed">
                    在下方输入框发送消息，回复、工具调用和文件变更会以结构化卡片实时呈现。
                  </p>
                </div>
              )}

            {/* Grouped turns */}
            {groups.map((group, groupIdx) => {
              if (group.kind === 'user') {
                const isUnsentDraftBubble =
                  showTerminalDraft &&
                  groupIdx === lastUserGroupIdx &&
                  group.text.trim() === trimmedTerminalDraft
                return (
                  <div key={group.key} className="flex flex-col items-end gap-1">
                    <div
                      className={cn(
                        'bg-secondary text-foreground max-w-[88%] rounded-2xl border border-border/60 px-3.5 py-2.5 text-[14px] leading-[1.6] whitespace-pre-wrap break-words sm:max-w-[78%]',
                        isUnsentDraftBubble && 'opacity-60 border-dashed',
                      )}
                    >
                      {group.text}
                      {group.attachments && group.attachments.length > 0 && (
                        <div className="mt-2 flex flex-wrap gap-1.5">
                          {group.attachments.map((att, idx) => (
                            <span
                              key={idx}
                              className="bg-background/80 text-muted-foreground rounded-md border border-border px-2 py-0.5 font-mono text-[11px]"
                            >
                              {String(att.name || att.path || att.type || `附件 ${idx + 1}`)}
                            </span>
                          ))}
                        </div>
                      )}
                    </div>
                    {(isUnsentDraftBubble || group.ts > 0) && (
                      <div className="flex items-center gap-1.5 px-1">
                        {isUnsentDraftBubble && (
                          <span className="bg-muted text-muted-foreground rounded px-1.5 py-0.5 text-[10px]">
                            终端未发送
                          </span>
                        )}
                        {group.ts > 0 && (
                          <span className="text-muted-foreground/75 text-[10.5px] tabular-nums">
                            {fmtTime(group.ts)}
                          </span>
                        )}
                      </div>
                    )}
                  </div>
                )
              }

              const assistantItems = groupConsecutiveTools(group.events)

              return (
                <div key={group.key} className="flex flex-col gap-2.5">
                  {assistantItems.map((item) => {
                    if (item.kind === 'tool_group') {
                      return (
                        <ToolCallGroup
                          key={item.key}
                          tools={item.tools}
                          toolResults={session.toolResults}
                          defaultOpen={!!prefs.autoExpandTools}
                        />
                      )
                    }
                    const ev = item.event
                    switch (ev.type) {
                      case 'thinking':
                        return (
                          <ThinkingBlock
                            key={ev.id}
                            text={ev.text}
                            defaultOpen={!!prefs.showThinking}
                            streaming={!!ev.delta && isBusy}
                          />
                        )

                      case 'assistant_delta':
                      case 'assistant_message':
                        return (
                          <div
                            key={ev.id}
                            className="group/msg rounded-2xl border border-border/70 bg-card px-4 py-3"
                          >
                            <MarkdownMessage content={ev.text} />
                            <div className="mt-1.5 flex items-center justify-between gap-2">
                              <span className="text-muted-foreground/70 text-[10.5px] tabular-nums">
                                {fmtTime(ev.ts)}
                                {ev.type === 'assistant_message' && ev.model ? ` · ${ev.model}` : ''}
                              </span>
                              {ev.type === 'assistant_message' && ev.text.trim() && (
                                <CopyMessageButton text={ev.text} />
                              )}
                            </div>
                          </div>
                        )

                      case 'tool_start':
                        return (
                          <ToolCallCard
                            key={ev.id}
                            start={ev}
                            result={session.toolResults[ev.tool_id]}
                            defaultOpen={!!prefs.autoExpandTools}
                          />
                        )

                      case 'tool_result': {
                        // Orphan tool_result whose tool_start lies before the loaded history window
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
                            defaultOpen={!!prefs.autoExpandTools}
                          />
                        )
                      }

                      case 'file_change':
                        return <DiffCard key={ev.id} event={ev} />

                      case 'permission_request':
                        return (
                          <PermissionCard
                            key={ev.id}
                            event={ev}
                            writable={writable}
                            submitting={resolvingReqId === ev.request_id}
                            onRespond={(decision, optionId) =>
                              handlePermission(ev.request_id, decision, optionId)
                            }
                            onSwitchToTerminal={onSwitchToTerminal}
                          />
                        )

                      case 'error':
                        return (
                          <div
                            key={ev.id}
                            className="bg-[var(--bad-bg)] text-[var(--bad)] flex items-start gap-2 rounded-xl border border-border px-3.5 py-2.5 text-xs"
                          >
                            <AlertTriangle className="mt-0.5 size-4 shrink-0" />
                            <div className="min-w-0 flex-1">
                              <div className="font-medium">
                                {ev.code ? `错误 (${ev.code})` : '执行错误'}
                              </div>
                              <div className="mt-0.5 whitespace-pre-wrap break-words opacity-95">
                                {ev.message}
                              </div>
                            </div>
                          </div>
                        )

                      default:
                        return null
                    }
                  })}
                </div>
              )
            })}

            {/* Optimistic pending user message */}
            {session.pendingText && (
              <div className="flex flex-col items-end gap-1">
                <div className="bg-secondary/70 text-foreground/85 max-w-[88%] rounded-2xl border border-dashed border-border px-3.5 py-2.5 text-[14px] leading-[1.6] whitespace-pre-wrap break-words sm:max-w-[78%]">
                  {session.pendingText}
                </div>
                <span className="text-muted-foreground inline-flex items-center gap-1 px-1 text-[10.5px]">
                  <Clock className="size-3" />
                  已发送，等待同步…
                </span>
              </div>
            )}

            {/* Live working spinner banner */}
            {(session.spinner || isBusy) && (
              <div className="text-muted-foreground flex items-center gap-2 rounded-xl border border-border/60 bg-card/70 px-3 py-2 text-xs">
                <span className="relative inline-block size-2 shrink-0 rounded-full bg-[var(--st-busy)] text-[var(--st-busy)] kore-pulse" />
                {session.spinner ? (
                  <span className="min-w-0 truncate">
                    <span className="text-[var(--claude)] mr-1 font-medium">✻</span>
                    <span className="text-foreground/90 font-medium">{session.spinner.verb}</span>
                    {session.spinner.meta && (
                      <span className="text-muted-foreground ml-1.5 font-mono text-[11px] tabular-nums">
                        ({session.spinner.meta})
                      </span>
                    )}
                  </span>
                ) : (
                  <span>{session.statusDetail || '正在生成…'}</span>
                )}
              </div>
            )}
          </div>
        </div>

        {/* Scroll to bottom floating pill */}
        {showScrollBtn && (
          <button
            type="button"
            onClick={scrollToBottom}
            aria-label="回到底部"
            className="bg-card/95 text-foreground hover:bg-accent absolute bottom-3 left-1/2 z-10 inline-flex -translate-x-1/2 items-center gap-1.5 rounded-full border border-border px-3 py-1.5 text-xs font-medium shadow-md backdrop-blur-xs transition-colors"
          >
            <ArrowDown className="size-3.5" />
            <span>回到底部</span>
          </button>
        )}
      </div>

      {/* Live tmux interactive permission / AskUserQuestion card */}
      {hasTmuxPrompt && session.promptScreen && (
        <div className="border-t border-border bg-[var(--warn-bg)]/55 px-3 py-2.5">
          <div className="mx-auto max-w-3xl">
            <div className="flex items-start gap-2">
              <ShieldAlert className="mt-0.5 size-4 shrink-0 text-[var(--warn)]" />
              <div className="min-w-0 flex-1">
                <div className="text-foreground text-[13px] font-semibold">
                  {session.promptScreen.question ||
                    (session.promptScreen.setup ? '终端需要交互确认' : '终端等待选择')}
                </div>
                {session.promptScreen.detail && (
                  <pre className="bg-[var(--term-bg)] text-[#e6edf3] mt-1.5 max-h-40 overflow-auto rounded-md border border-border px-2.5 py-2 font-mono text-[11.5px] leading-[1.5] whitespace-pre-wrap break-words">
                    {session.promptScreen.detail}
                  </pre>
                )}
                <div className="mt-2.5 flex flex-wrap items-center gap-1.5">
                  {session.promptScreen.opts?.map((opt, idx) => (
                    <Button
                      key={`${opt.n}:${opt.label}`}
                      type="button"
                      size="sm"
                      variant={idx === 0 ? 'default' : 'outline'}
                      disabled={!writable || promptSubmitting}
                      onClick={() => handlePromptScreenOption('allow', opt.n)}
                      className={cn(
                        'h-7 gap-1.5 text-xs',
                        idx === 0 && 'bg-[var(--claude)] text-white hover:bg-[var(--claude)]/90',
                      )}
                    >
                      {promptSubmitting && <Loader2 className="size-3 animate-spin" />}
                      <span className="font-mono opacity-80">{opt.n}</span>
                      <span>{opt.label}</span>
                    </Button>
                  ))}
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    disabled={!writable || promptSubmitting}
                    onClick={() => handlePromptScreenOption('deny', 'Escape')}
                    className="h-7 font-mono text-xs"
                  >
                    Esc
                  </Button>
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    onClick={onSwitchToTerminal}
                    className="ml-auto h-7 gap-1 text-xs"
                  >
                    <Terminal className="size-3.5" />
                    切到终端
                  </Button>
                </div>
                {!writable && (
                  <p className="text-muted-foreground mt-1.5 text-[11px]">
                    当前会话为只读模式，无法直接操作终端选项。
                  </p>
                )}
              </div>
            </div>
          </div>
        </div>
      )}

      {/* Unsent terminal draft banner */}
      {showTerminalDraft && (
        <div className="border-t border-border bg-secondary/60 px-3 py-2">
          <div className="mx-auto flex max-w-3xl flex-wrap items-center gap-2 text-xs">
            <span className="text-muted-foreground min-w-0 flex-1 truncate">
              <span>终端输入框有未发送内容: </span>
              <span className="text-foreground font-mono" title={trimmedTerminalDraft}>
                {terminalDraftPreview}
              </span>
            </span>
            <div className="flex shrink-0 items-center gap-1.5">
              <Button
                type="button"
                size="sm"
                disabled={!writable || draftActionBusy !== null}
                onClick={handleSendTerminalDraft}
                className="h-7 gap-1 bg-[var(--claude)] px-2.5 text-[11.5px] text-white hover:bg-[var(--claude)]/90"
              >
                {draftActionBusy === 'send' ? (
                  <Loader2 className="size-3 animate-spin" />
                ) : (
                  <SendHorizontal className="size-3" />
                )}
                直接发送
              </Button>
              <Button
                type="button"
                size="sm"
                variant="outline"
                disabled={!writable || draftActionBusy !== null}
                onClick={handlePullTerminalDraft}
                className="h-7 gap-1 px-2.5 text-[11.5px]"
              >
                {draftActionBusy === 'pull' ? (
                  <Loader2 className="size-3 animate-spin" />
                ) : (
                  <PencilLine className="size-3" />
                )}
                拿回编辑
              </Button>
              <Button
                type="button"
                size="sm"
                variant="outline"
                disabled={!writable || draftActionBusy !== null}
                onClick={handleClearTerminalDraft}
                className="h-7 gap-1 px-2 text-[11.5px]"
              >
                {draftActionBusy === 'clear' ? (
                  <Loader2 className="size-3 animate-spin" />
                ) : (
                  <Trash2 className="size-3" />
                )}
                清空
              </Button>
            </div>
          </div>
        </div>
      )}

      {/* Composer */}
      <ChatComposer
        draft={session.draft}
        onDraftChange={(text) => setDraft(key, text)}
        onSend={handleSend}
        onCancel={handleCancel}
        onSwitchToTerminal={onSwitchToTerminal}
        writable={writable}
        busy={isBusy}
        sending={session.sending}
        cancelling={cancelling}
      />
    </div>
  )
}
