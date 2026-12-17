import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'
import {
  AlertTriangle,
  ArrowDown,
  Brain,
  Check,
  ChevronUp,
  Clock,
  Copy,
  Ellipsis,
  GitFork,
  Link2,
  Loader2,
  MessageSquare,
  MessageSquareQuote,
  RotateCw,
  Search,
  ShieldCheck,
  ShieldQuestion,
  Terminal,
  Wrench,
} from 'lucide-react'
import { toast } from 'sonner'
import type {
  ChatAttachmentPayload,
  ChatDeltaResponse,
  ChatEvent,
  ChatModelInfo,
  FileChangeEvent,
  MediaAttachment,
  QuestionEvent,
  SubagentUpdateEvent,
  TaskListEvent,
  ToolStartEvent,
} from '@/lib/chat/events'
import type {
  InteractionMode,
  ResponseCapability,
  RuntimeMode,
} from '@/lib/contracts.generated'
import {
  chatKey,
  classifyDeltaBindingChange,
  commitDelta,
  commitHistory,
  commitOlderHistory,
  commitPermissionResolved,
  getChatSession,
  normalizeInteractionMode,
  normalizeRuntimeMode,
  patchChatSession,
  setDraft,
  setPendingText,
  setScrollState,
  useChatSession,
} from '@/lib/chat/store'
import {
  cancelChatTurn,
  clearQueuedChatMessages,
  compactChatSession,
  deleteQueuedChatMessage,
  enqueueChatMessage,
  fetchChatDelta,
  fetchChatHistory,
  fetchChatModels,
  handoffSession,
  moveQueuedChatMessage,
  respondChatPermission,
  sendChatMessage,
  setChatMode,
  setChatModel,
  setChatPrefix,
  steerChatNow,
  steerChatTurn,
  subscribeChat,
  updateQueuedChatMessage,
} from '@/lib/chat/transport'
import { pushComposerContext, setActiveComposerKey } from '@/lib/chat/composer-bridge'
import {
  useProviderCapabilities,
  useSessionProjection,
} from '@/lib/runtime/client-runtime'
import { sessionPrefKey, setSessionPref, useSessionPref } from '@/lib/session-prefs'
import { kPost } from '@/lib/api'
import { useRosterCtx } from '@/lib/roster-context'
import { copyText } from '@/lib/clipboard'
import { cn } from '@/lib/utils'
import { Button } from '@/components/ui/button'
import {
  DropdownMenu,
  DropdownMenuCheckboxItem,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'
import { Hint } from '@/components/Hint'
import { BindingBadge } from './BindingBadge'
import { ContextUsageRing } from './ContextUsageRing'
import { MarkdownMessage } from './MarkdownMessage'
import { ThinkingBlock } from './ThinkingBlock'
import { ToolCallCard, ToolCallGroup } from './ToolCallCard'
import { DiffCard } from './DiffCard'
import { PermissionCard } from './PermissionCard'
import { ChatComposer } from './ChatComposer'
import { SubagentRunCard } from './SubagentRunCard'
import { SubagentSheet } from './SubagentSheet'
import { BackgroundTaskRow } from './BackgroundTaskRow'
import { TaskListCard } from './TaskListCard'
import { QuestionCard } from './QuestionCard'
import { NoticeRow } from './NoticeRow'
import { AgentMessageRow } from './AgentMessageRow'
import { PlanReviewCard } from './PlanReviewCard'
import { MediaGallery } from './MediaGallery'
import { TurnDiffRollup } from './TurnDiffRollup'
import { AssistantSelectionToolbar } from './AssistantSelectionToolbar'
import { ThreadFindBar } from './ThreadFindBar'
import { TimelineMinimap, type MinimapEntry } from './TimelineMinimap'

export interface ChatViewProps {
  nodeIp: string
  name: string
  writable: boolean
  provider?: string
  runtime?: string
  pane?: string
  sessionState?: string
  boundSessionId?: string
  onWake?: () => Promise<void> | void
  active: boolean
  visible?: boolean
  onSwitchToTerminal: () => void
  onHandoffComplete?: (newName: string) => void
  onOpenFile?: (path: string) => void
}

const INITIAL_HISTORY_LIMIT = 30
const LOAD_OLDER_LIMIT = 50
const PROGRAMMATIC_SCROLL_GUARD_MS = 80
const AUTO_LOAD_OLDER_THRESHOLD_PX = 120

const RUNTIME_LABELS: Record<string, string> = {
  structured: '原生',
  tmux: 'tmux',
  'native-pty': 'PTY',
}

function fmtTime(ts: number): string {
  if (!ts) return ''
  const d = new Date(ts * 1000)
  return `${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`
}

function fmtDuration(ms?: number): string {
  if (typeof ms !== 'number' || !Number.isFinite(ms) || ms <= 500) return ''
  const totalSec = Math.round(ms / 1000)
  if (totalSec < 60) return `${totalSec}s`
  const mins = Math.floor(totalSec / 60)
  const secs = totalSec % 60
  if (mins < 60) return secs > 0 ? `${mins}m ${secs}s` : `${mins}m`
  const hrs = Math.floor(mins / 60)
  const remMins = mins % 60
  return remMins > 0 ? `${hrs}h ${remMins}m` : `${hrs}h`
}

function isRemoteUpgradeError(msg: string): boolean {
  const lower = msg.toLowerCase()
  return (
    lower.includes('upgrade') ||
    lower.includes('升级') ||
    lower.includes('not found') ||
    lower.includes('unknown action') ||
    lower.includes('404') ||
    lower.includes('unsupported')
  )
}

type RenderGroup =
  | {
      kind: 'user'
      key: string
      ts: number
      text: string
      attachments?: Array<Record<string, unknown>>
      media?: MediaAttachment[]
    }
  | { kind: 'assistant'; key: string; ts: number; events: ChatEvent[]; durationMs?: number }

function groupEventsIntoTurns(events: ChatEvent[], toolStartIds: Set<string>): RenderGroup[] {
  const groups: RenderGroup[] = []
  let currentAssistant: {
    kind: 'assistant'
    key: string
    ts: number
    events: ChatEvent[]
    durationMs?: number
  } | null = null

  const flushAssistant = () => {
    if (currentAssistant && currentAssistant.events.length > 0) {
      groups.push(currentAssistant)
    }
    currentAssistant = null
  }

  for (const ev of events) {
    if (ev.type === 'usage' || ev.type === 'status') {
      continue
    }
    if (ev.type === 'turn_end') {
      if (
        currentAssistant &&
        typeof ev.duration_ms === 'number' &&
        Number.isFinite(ev.duration_ms) &&
        ev.duration_ms > 0
      ) {
        currentAssistant.durationMs = (currentAssistant.durationMs ?? 0) + ev.duration_ms
      }
      continue
    }
    if (ev.type === 'tool_result' && ev.tool_id && toolStartIds.has(ev.tool_id)) {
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
        media: ev.media,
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
  | { kind: 'event'; event: ChatEvent; prevTaskList?: TaskListEvent }
  | { kind: 'tool_group'; key: string; tools: ToolStartEvent[] }
  | { kind: 'subagent_group'; key: string; agents: SubagentUpdateEvent[] }

function groupConsecutiveItems(
  events: ChatEvent[],
  initialTaskList?: TaskListEvent,
): { items: AssistantItem[]; lastTaskList?: TaskListEvent } {
  const items: AssistantItem[] = []
  let toolRun: ToolStartEvent[] = []
  let subagentRun: SubagentUpdateEvent[] = []
  let prevTaskList = initialTaskList

  const flushTools = () => {
    if (toolRun.length === 1) {
      items.push({ kind: 'event', event: toolRun[0] })
    } else if (toolRun.length >= 2) {
      items.push({ kind: 'tool_group', key: `tg:${toolRun[0].id}`, tools: toolRun })
    }
    toolRun = []
  }

  const flushSubagents = () => {
    if (subagentRun.length > 0) {
      items.push({ kind: 'subagent_group', key: `sg:${subagentRun[0].id}`, agents: subagentRun })
    }
    subagentRun = []
  }

  for (const ev of events) {
    if (ev.type === 'tool_start') {
      flushSubagents()
      toolRun.push(ev)
    } else if (ev.type === 'subagent_update') {
      flushTools()
      subagentRun.push(ev)
    } else {
      flushTools()
      flushSubagents()
      if (ev.type === 'task_list') {
        items.push({ kind: 'event', event: ev, prevTaskList })
        prevTaskList = ev
      } else {
        items.push({ kind: 'event', event: ev })
      }
    }
  }
  flushTools()
  flushSubagents()
  return { items, lastTaskList: prevTaskList }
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
      className="flex size-6 items-center justify-center rounded-md text-chat-foreground-faint transition-colors hover:bg-accent hover:text-chat-foreground"
    >
      {copied ? <Check className="size-3.5 text-[var(--ok)]" /> : <Copy className="size-3.5" />}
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
  sessionState,
  boundSessionId,
  onWake,
  active,
  visible = true,
  onSwitchToTerminal,
  onHandoffComplete,
  onOpenFile,
}: ChatViewProps) {
  const key = chatKey(nodeIp, name)
  const prefKey = sessionPrefKey(nodeIp, name)
  const session = useChatSession(key)
  const prefs = useSessionPref(prefKey)
  const { roster, refresh } = useRosterCtx()

  const scrollRef = useRef<HTMLDivElement>(null)
  const contentRef = useRef<HTMLDivElement>(null)
  const stickBottomRef = useRef(true)
  const visibleRef = useRef(visible)
  const prevVisibleRef = useRef(visible)
  const prevLoadingRef = useRef(session.loading)
  const snappedKeyRef = useRef<string | null>(null)
  const snappedRef = useRef(false)
  const programmaticScrollUntilRef = useRef(0)
  const pendingPrependAnchorRef = useRef<{ prevHeight: number; prevTop: number } | null>(null)
  const rebindReloadingRef = useRef(false)

  const [cancelling, setCancelling] = useState(false)
  const [compacting, setCompacting] = useState(false)
  const [handoffing, setHandoffing] = useState(false)
  const [waking, setWaking] = useState(false)
  const [wakeSending, setWakeSending] = useState(false)
  const [wokenLocally, setWokenLocally] = useState(false)
  const wakeSendingRef = useRef(false)
  const [resolvingReqId, setResolvingReqId] = useState<string | null>(null)
  const [draftActionBusy, setDraftActionBusy] = useState<'send' | 'pull' | 'clear' | null>(null)
  const [promptSubmitting, setPromptSubmitting] = useState(false)
  const [modelsState, setModelsState] = useState<{
    key: string
    models: ChatModelInfo[]
    modes: string[]
  } | null>(null)
  const [activeSubagent, setActiveSubagent] = useState<{ key: string; agentId: string } | null>(
    null,
  )
  const sessionProjection = useSessionProjection(nodeIp, name)
  const activeSubagentId = activeSubagent?.key === key ? activeSubagent.agentId : null
  const setActiveSubagentId = useCallback(
    (aid: string | null) => setActiveSubagent(aid ? { key, agentId: aid } : null),
    [key],
  )

  const writeScrollTop = useCallback(
    (el: HTMLDivElement, top: number, guardMs = PROGRAMMATIC_SCROLL_GUARD_MS) => {
      programmaticScrollUntilRef.current = performance.now() + guardMs
      el.scrollTop = top
    },
    [],
  )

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
        const resp = await fetchChatHistory(nodeIp, name, {
          limit: INITIAL_HISTORY_LIMIT,
          pane,
        })
        commitHistory(key, resp)
      } catch (err) {
        patchChatSession(key, {
          loading: false,
          error: err instanceof Error ? err.message : String(err),
        })
      } finally {
        rebindReloadingRef.current = false
      }
    },
    [key, nodeIp, name, pane],
  )

  const handleDelta = useCallback(
    (delta: Pick<ChatDeltaResponse, 'events'> & Partial<ChatDeltaResponse>) => {
      const prev = getChatSession(key)
      const { becameUnbound, rebound } = classifyDeltaBindingChange(prev, delta)
      const newlyBoundLarge =
        prev.transcriptBound === false &&
        delta.transcript_bound === true &&
        typeof delta.size === 'number' &&
        typeof delta.offset === 'number' &&
        delta.size > delta.offset

      commitDelta(key, delta)

      if (becameUnbound || rebound || newlyBoundLarge) {
        setActiveSubagentId(null)
        pendingPrependAnchorRef.current = null
        stickBottomRef.current = true
        snappedRef.current = false
      }

      if (
        (rebound || newlyBoundLarge) &&
        delta.transcript_bound !== false &&
        !rebindReloadingRef.current
      ) {
        rebindReloadingRef.current = true
        void loadInitialHistory(false)
      }
    },
    [key, loadInitialHistory, setActiveSubagentId],
  )

  // Fetch initial history only on first-ever load; cached sessions catch up via lightweight delta
  useEffect(() => {
    pendingPrependAnchorRef.current = null
    rebindReloadingRef.current = false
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
          if (!cancelled && delta.ok) handleDelta(delta)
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
  }, [key, nodeIp, name, pane, loadInitialHistory, handleDelta])

  // Real-time delta subscription while ChatView is visible AND initial tail cursor is established
  useEffect(() => {
    if (!visible || !session.initialized) return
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
        handleDelta(delta)
      },
    )
    return unsub
  }, [visible, session.initialized, key, nodeIp, name, pane, handleDelta])

  // Keep pinned to bottom whenever inner content or scroll viewport resizes
  useEffect(() => {
    const contentEl = contentRef.current
    const scrollEl = scrollRef.current
    if (!contentEl && !scrollEl) return
    const ro = new ResizeObserver(() => {
      const el = scrollRef.current
      if (!el || !visibleRef.current || el.clientHeight === 0) return
      if (!snappedRef.current) {
        const cur = getChatSession(key)
        if (cur.initialized && !cur.loading) {
          if (cur.pinnedBottom || cur.scrollTop === null) {
            stickBottomRef.current = true
            writeScrollTop(el, el.scrollHeight)
          } else {
            stickBottomRef.current = false
            writeScrollTop(el, cur.scrollTop)
          }
          snappedKeyRef.current = key
          snappedRef.current = true
          el.style.opacity = ''
        }
        return
      }
      if (!stickBottomRef.current) return
      writeScrollTop(el, el.scrollHeight)
    })
    if (contentEl) ro.observe(contentEl)
    if (scrollEl) ro.observe(scrollEl)
    return () => ro.disconnect()
  }, [key, writeScrollTop])

  // Catch up via lightweight delta when returning from Terminal view
  useEffect(() => {
    const wasVisible = prevVisibleRef.current
    prevVisibleRef.current = visible
    if (!visible || wasVisible) return

    const cur = getChatSession(key)
    let cancelled = false
    if (cur.initialized) {
      fetchChatDelta(nodeIp, name, {
        offset: cur.endOffset,
        inode: cur.inode,
        after_seq: cur.lastSeq,
        pane,
      })
        .then((delta) => {
          if (!cancelled && delta.ok) handleDelta(delta)
        })
        .catch(() => {
          /* live subscription will retry */
        })
    }
    return () => {
      cancelled = true
    }
  }, [visible, key, nodeIp, name, pane, handleDelta])

  // Synchronously snap to bottom (or saved position) BEFORE browser paint on initial load,
  // session switch, or returning from Terminal view — eliminates any flash of old messages at top.
  useLayoutEffect(() => {
    const wasLoading = prevLoadingRef.current
    prevLoadingRef.current = session.loading

    if (!visible) {
      snappedKeyRef.current = null
      snappedRef.current = false
      return
    }

    if (session.loading || !session.initialized) {
      if (snappedKeyRef.current !== key) {
        snappedRef.current = false
      }
      return
    }

    const finishedLoading = wasLoading && !session.loading
    const needsSnap = snappedKeyRef.current !== key || !snappedRef.current || finishedLoading
    if (!needsSnap) return

    const el = scrollRef.current
    if (!el) return
    if (el.clientHeight === 0 && session.events.length > 0) {
      snappedRef.current = false
      el.style.opacity = '0'
      return
    }

    const cur = getChatSession(key)
    if (cur.pinnedBottom || cur.scrollTop === null) {
      stickBottomRef.current = true
      writeScrollTop(el, el.scrollHeight)
    } else {
      stickBottomRef.current = false
      writeScrollTop(el, cur.scrollTop)
    }
    snappedKeyRef.current = key
    snappedRef.current = true
    el.style.opacity = ''
  }, [key, visible, session.loading, session.initialized, session.events.length, writeScrollTop])

  // Preserve exact scroll anchor synchronously before paint when older messages prepend
  useLayoutEffect(() => {
    const anchor = pendingPrependAnchorRef.current
    if (!anchor) return
    pendingPrependAnchorRef.current = null
    const el = scrollRef.current
    if (!el) return
    const deltaH = el.scrollHeight - anchor.prevHeight
    if (deltaH > 0) {
      const nextTop = anchor.prevTop + deltaH
      writeScrollTop(el, nextTop)
      const dist = el.scrollHeight - nextTop - el.clientHeight
      const nearBottom = dist < 72
      stickBottomRef.current = nearBottom
      setScrollState(key, nextTop, nearBottom)
    }
  }, [key, session.events, writeScrollTop])

  // Auto-scroll on incoming events or live spinner updates when pinned near bottom
  const lastEventSig = useMemo(() => {
    const len = session.events.length
    const spinSig = session.spinner ? `${session.spinner.verb}:${session.spinner.meta || ''}` : ''
    if (len === 0) return `0:${session.pendingText || ''}:${spinSig}`
    const last = session.events[len - 1]
    const textLen = 'text' in last && typeof last.text === 'string' ? last.text.length : 0
    return `${last.id}:${textLen}:${session.pendingText || ''}:${spinSig}`
  }, [session.events, session.pendingText, session.spinner])

  useLayoutEffect(() => {
    const el = scrollRef.current
    if (!el || !visible || !snappedRef.current || !stickBottomRef.current) return
    writeScrollTop(el, el.scrollHeight)
  }, [lastEventSig, visible, writeScrollTop])

  const loadOlder = useCallback(async () => {
    const cur = getChatSession(key)
    if (cur.loadingMore || !cur.hasMore || cur.nextBeforeOffset === null) return
    patchChatSession(key, { loadingMore: true })
    try {
      const resp = await fetchChatHistory(nodeIp, name, {
        limit: LOAD_OLDER_LIMIT,
        before_offset: cur.nextBeforeOffset,
        pane,
      })
      const liveEl = scrollRef.current
      if (liveEl) {
        pendingPrependAnchorRef.current = {
          prevHeight: liveEl.scrollHeight,
          prevTop: liveEl.scrollTop,
        }
      }
      commitOlderHistory(key, resp)
    } catch (err) {
      pendingPrependAnchorRef.current = null
      patchChatSession(key, { loadingMore: false })
      toast.error('加载更早消息失败', {
        description: err instanceof Error ? err.message : String(err),
      })
    }
  }, [key, nodeIp, name, pane])

  const handleScroll = () => {
    const el = scrollRef.current
    if (!el || !visible || session.loading || el.clientHeight === 0) return
    if (!snappedRef.current) return
    if (performance.now() < programmaticScrollUntilRef.current) return

    const dist = el.scrollHeight - el.scrollTop - el.clientHeight
    const nearBottom = dist < 72
    stickBottomRef.current = nearBottom
    setScrollState(key, el.scrollTop, nearBottom)

    if (
      el.scrollTop < AUTO_LOAD_OLDER_THRESHOLD_PX &&
      !stickBottomRef.current &&
      session.hasMore &&
      !session.loadingMore
    ) {
      void loadOlder()
    }
  }

  const scrollToBottom = () => {
    const el = scrollRef.current
    if (!el) return
    stickBottomRef.current = true
    programmaticScrollUntilRef.current = performance.now() + 450
    setScrollState(key, el.scrollHeight, true)
    el.scrollTo({ top: el.scrollHeight, behavior: 'smooth' })
  }

  const rosterSession = useMemo(
    () => roster?.sessions?.find((s) => s.node_ip === nodeIp && s.name === name),
    [roster?.sessions, nodeIp, name],
  )

  const effectiveProvider = (session.provider || propProvider || '').toLowerCase()
  const providerCaps = useProviderCapabilities(effectiveProvider)
  const effectiveRuntime = (session.runtime || propRuntime || 'tmux').toLowerCase()
  const providerLabel = providerCaps.label || (effectiveProvider || undefined)
  const runtimeLabel = RUNTIME_LABELS[effectiveRuntime] ?? (effectiveRuntime || undefined)
  const effectiveProviderSessionId =
    session.providerSessionId || boundSessionId || rosterSession?.bound_session_id || rosterSession?.provider_session_id || ''
  const isTerminalOnly = !providerCaps.supports_structured && providerCaps.default_view === 'terminal'
  const rawDormantState = sessionState ?? rosterSession?.state
  const isRosterDormant = rawDormantState === 'dormant' || Boolean(rosterSession?.dormant)
  const isDormant = isRosterDormant && !wokenLocally

  useEffect(() => {
    setWaking(false)
    setWakeSending(false)
    setWokenLocally(false)
    wakeSendingRef.current = false
  }, [key])

  useEffect(() => {
    if (!isRosterDormant && wokenLocally) {
      setWokenLocally(false)
    }
  }, [isRosterDormant, wokenLocally])

  const handleWakeSession = useCallback(async (): Promise<boolean> => {
    if (!writable || waking) return false
    setWaking(true)
    try {
      if (onWake) {
        await onWake()
      } else {
        await kPost('wake', { node_ip: nodeIp, name })
        refresh()
      }
      setWokenLocally(true)
      void loadInitialHistory(false)
      return true
    } catch (err) {
      toast.error('唤醒失败', {
        description: err instanceof Error ? err.message : String(err),
      })
      return false
    } finally {
      setWaking(false)
    }
  }, [writable, waking, onWake, nodeIp, name, refresh, loadInitialHistory])

  const projMeta = sessionProjection?.meta || {}
  const effectiveRuntimeMode: RuntimeMode | '' =
    session.runtimeMode ||
    normalizeRuntimeMode(
      typeof projMeta.runtime_mode === 'string'
        ? projMeta.runtime_mode
        : typeof projMeta.permission_mode === 'string'
          ? projMeta.permission_mode
          : session.permissionMode,
    )
  const effectiveInteractionMode: InteractionMode =
    session.interactionMode ||
    normalizeInteractionMode(
      typeof projMeta.interaction_mode === 'string' ? projMeta.interaction_mode : undefined,
      typeof projMeta.permission_mode === 'string'
        ? projMeta.permission_mode
        : session.permissionMode,
    ) ||
    'default'
  const effectiveModel =
    session.model ||
    session.usage.model ||
    (typeof projMeta.model === 'string' ? projMeta.model : '')
  const effectiveEffort =
    session.effort || (typeof projMeta.effort === 'string' ? projMeta.effort : '')
  const effectiveServiceTier =
    session.serviceTier ||
    (typeof projMeta.service_tier === 'string' ? projMeta.service_tier : '')
  const effectiveContextPct =
    session.contextPct ??
    (typeof projMeta.context_pct === 'number' && Number.isFinite(projMeta.context_pct)
      ? Math.max(0, Math.min(100, Math.round(projMeta.context_pct)))
      : null)

  const handleSend = async (text: string, attachments?: ChatAttachmentPayload[]) => {
    if (wakeSendingRef.current) return
    if (isDormant) {
      if (!writable) {
        toast.error('会话处于休眠只读状态', {
          description: '当前为只读模式，无法唤醒并发送消息',
        })
        return
      }
      wakeSendingRef.current = true
      setWakeSending(true)
      try {
        const woke = await handleWakeSession()
        if (!woke) return
        // Brief pause so the woken process attaches its PTY/stdin before message delivery.
        await new Promise((resolve) => setTimeout(resolve, 600))
      } finally {
        wakeSendingRef.current = false
        setWakeSending(false)
      }
    }
    setDraft(key, '')
    const displayPending =
      text.trim() ||
      (attachments && attachments.length > 0
        ? attachments.map((a) => `[${a.type === 'image' ? '图片' : '文件'}: ${a.name || a.path}]`).join(' ')
        : '')
    setPendingText(key, displayPending)
    patchChatSession(key, { sending: true, error: null })
    stickBottomRef.current = true
    setScrollState(key, scrollRef.current?.scrollHeight ?? null, true)
    try {
      await sendChatMessage(nodeIp, name, text, {
        pane,
        attachments: providerCaps.supports_attachments && attachments?.length ? attachments : undefined,
        model: effectiveModel || undefined,
        effort: effectiveEffort || undefined,
        runtime_mode: effectiveRuntimeMode || undefined,
        interaction_mode: effectiveInteractionMode || undefined,
        service_tier: effectiveServiceTier || undefined,
      })
      patchChatSession(key, { sending: false, status: 'busy' })
    } catch (err) {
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

  const handlePermission = async (
    requestId: string,
    decision: string,
    optionId?: string,
    feedback?: string,
    responseCapability?: ResponseCapability,
  ) => {
    if (responseCapability === 'not_resumable') return
    if (responseCapability === 'message' || !requestId) {
      const msg = feedback?.trim() || (decision === 'accept' ? '批准并继续' : decision)
      await handleSend(msg)
      if (requestId) commitPermissionResolved(key, requestId, decision, feedback)
      return
    }
    setResolvingReqId(requestId)
    try {
      await respondChatPermission(nodeIp, name, requestId, decision, optionId, feedback, undefined, {
        pane,
      })
      commitPermissionResolved(key, requestId, decision, feedback)
    } catch (err) {
      toast.error('权限响应失败', {
        description: err instanceof Error ? err.message : String(err),
      })
    } finally {
      setResolvingReqId(null)
    }
  }

  const handleQuestionAnswer = async (
    ev: QuestionEvent,
    answerText: string,
    answers: Record<string, string>,
  ): Promise<boolean> => {
    if (!writable || ev.response_capability === 'not_resumable') return false
    if (ev.request_id && ev.response_capability !== 'message') {
      setResolvingReqId(ev.request_id)
      try {
        await respondChatPermission(
          nodeIp,
          name,
          ev.request_id,
          'accept',
          undefined,
          undefined,
          answers,
          { pane },
        )
        commitPermissionResolved(key, ev.request_id, 'accept', answerText)
        return true
      } catch (err) {
        toast.error('提交回答失败', {
          description: err instanceof Error ? err.message : String(err),
        })
        return false
      } finally {
        setResolvingReqId(null)
      }
    }
    await handleSend(answerText)
    return true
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

  // ---- Composer 2.0: active composer tracking, server-side Queue/Steer, Quote ----
  const [queueBusyId, setQueueBusyId] = useState<string | null>(null)
  const streamWrapRef = useRef<HTMLDivElement>(null)

  useEffect(() => {
    if (active && visible) {
      setActiveComposerKey(key)
    }
  }, [active, visible, key])

  const handleQuoteExcerpt = useCallback(
    (excerpt: string) => {
      const clean = excerpt.trim()
      if (!clean) return
      pushComposerContext(key, {
        kind: 'quote',
        label: '引用回复',
        text: clean,
      })
    },
    [key],
  )

  const handleEnqueue = useCallback(
    async (text: string) => {
      if (!writable) return
      try {
        const res = await enqueueChatMessage(nodeIp, name, text, { pane })
        if (Array.isArray(res.items)) patchChatSession(key, { queue: res.items })
        toast.success('已加入待发送队列')
      } catch (err) {
        toast.error('加入队列失败', {
          description: err instanceof Error ? err.message : String(err),
        })
      }
    },
    [writable, nodeIp, name, pane, key],
  )

  const handleSteer = useCallback(
    async (text: string) => {
      if (!writable) return
      const useInterrupt = !providerCaps.supports_active_steering
      patchChatSession(key, { sending: true })
      try {
        await steerChatTurn(nodeIp, name, text, useInterrupt, pane)
        setPendingText(key, text)
        toast.success(providerCaps.supports_active_steering ? '已实时引导当前轮次' : '已中断并发送')
      } catch (err) {
        toast.error('立即发送失败', {
          description: err instanceof Error ? err.message : String(err),
        })
      } finally {
        patchChatSession(key, { sending: false })
      }
    },
    [writable, nodeIp, name, pane, key, providerCaps.supports_active_steering],
  )

  const handleSteerQueuedItem = useCallback(
    async (itemId: string) => {
      if (!writable) return
      setQueueBusyId(itemId)
      try {
        const res = await steerChatNow(nodeIp, name, {
          itemId,
          pane,
          interrupt: !providerCaps.supports_active_steering,
        })
        if (Array.isArray(res.items)) patchChatSession(key, { queue: res.items })
        toast.success('已立即发出排队消息')
      } catch (err) {
        toast.error('发出失败', {
          description: err instanceof Error ? err.message : String(err),
        })
      } finally {
        setQueueBusyId(null)
      }
    },
    [writable, nodeIp, name, pane, key, providerCaps.supports_active_steering],
  )

  const handleEditQueuedItem = useCallback(
    async (itemId: string, nextText: string) => {
      setQueueBusyId(itemId)
      try {
        const res = await updateQueuedChatMessage(nodeIp, name, itemId, nextText)
        if (Array.isArray(res.items)) patchChatSession(key, { queue: res.items })
      } catch (err) {
        toast.error('修改失败', {
          description: err instanceof Error ? err.message : String(err),
        })
      } finally {
        setQueueBusyId(null)
      }
    },
    [nodeIp, name, key],
  )

  const handleMoveQueuedItem = useCallback(
    async (itemId: string, dir: 'up' | 'down') => {
      setQueueBusyId(itemId)
      try {
        const res = await moveQueuedChatMessage(nodeIp, name, itemId, dir)
        if (Array.isArray(res.items)) patchChatSession(key, { queue: res.items })
      } catch (err) {
        toast.error('排序失败', {
          description: err instanceof Error ? err.message : String(err),
        })
      } finally {
        setQueueBusyId(null)
      }
    },
    [nodeIp, name, key],
  )

  const handleDeleteQueuedItem = useCallback(
    async (itemId: string) => {
      setQueueBusyId(itemId)
      try {
        const res = await deleteQueuedChatMessage(nodeIp, name, itemId)
        if (Array.isArray(res.items)) patchChatSession(key, { queue: res.items })
      } catch (err) {
        toast.error('移除失败', {
          description: err instanceof Error ? err.message : String(err),
        })
      } finally {
        setQueueBusyId(null)
      }
    },
    [nodeIp, name, key],
  )

  const handleClearQueue = useCallback(async () => {
    try {
      await clearQueuedChatMessages(nodeIp, name)
      patchChatSession(key, { queue: [] })
      toast.success('已清空待发送队列')
    } catch (err) {
      toast.error('清空队列失败', {
        description: err instanceof Error ? err.message : String(err),
      })
    }
  }, [nodeIp, name, key])

  const availableModels = useMemo(
    () => (modelsState?.key === key ? modelsState.models : []),
    [modelsState, key],
  )
  const availableModes = useMemo(() => {
    if (session.availableModes.length > 0) return session.availableModes
    if (modelsState?.key === key && modelsState.modes.length > 0) return modelsState.modes
    return Array.isArray(projMeta.available_modes)
      ? projMeta.available_modes.map((m) => String(m))
      : []
  }, [session.availableModes, modelsState, key, projMeta.available_modes])

  // Fetch live models & mode metadata when chat session becomes visible
  useEffect(() => {
    if (!visible || !session.initialized || !providerCaps.supports_model_switch) return
    let alive = true
    void fetchChatModels(nodeIp, name)
      .then((res) => {
        if (!alive || !res?.ok) return
        const parsedModels: ChatModelInfo[] = Array.isArray(res.models)
          ? res.models
              .map((m) => (typeof m === 'string' ? { id: m, label: m } : m))
              .filter((m) => Boolean(m && m.id))
          : []
        const parsedModes = Array.isArray(res.available_modes)
          ? res.available_modes.map((m) => String(m))
          : []
        setModelsState({ key, models: parsedModels, modes: parsedModes })
        const patch: Partial<ReturnType<typeof getChatSession>> = {}
        const cur = getChatSession(key)
        if (res.current_model && !cur.model) patch.model = res.current_model
        if (res.current_effort && !cur.effort) patch.effort = res.current_effort
        if (res.service_tier && !cur.serviceTier) patch.serviceTier = res.service_tier
        const rm = normalizeRuntimeMode(res.runtime_mode)
        if (rm && !cur.runtimeMode) patch.runtimeMode = rm
        const im = normalizeInteractionMode(res.interaction_mode)
        if (im && cur.interactionMode === 'default') patch.interactionMode = im
        if (parsedModes.length > 0 && cur.availableModes.length === 0) {
          patch.availableModes = parsedModes
        }
        if (Object.keys(patch).length > 0) patchChatSession(key, patch)
      })
      .catch(() => {
        /* fallback to providerCaps.default_models */
      })
    return () => {
      alive = false
    }
  }, [visible, session.initialized, providerCaps.supports_model_switch, nodeIp, name, key])

  const handleSetRuntimeMode = useCallback(
    async (nextMode: RuntimeMode) => {
      if (!writable) return
      const prev = getChatSession(key).runtimeMode
      patchChatSession(key, { runtimeMode: nextMode })
      try {
        await setChatMode(nodeIp, name, { runtime_mode: nextMode })
      } catch (err) {
        patchChatSession(key, { runtimeMode: prev })
        toast.error('切换权限模式失败', {
          description: err instanceof Error ? err.message : String(err),
        })
      }
    },
    [writable, key, nodeIp, name],
  )

  const handleSetInteractionMode = useCallback(
    async (nextMode: InteractionMode) => {
      if (!writable) return
      const prev = getChatSession(key).interactionMode
      patchChatSession(key, { interactionMode: nextMode })
      try {
        await setChatMode(nodeIp, name, { interaction_mode: nextMode })
      } catch (err) {
        patchChatSession(key, { interactionMode: prev })
        toast.error('切换规划模式失败', {
          description: err instanceof Error ? err.message : String(err),
        })
      }
    },
    [writable, key, nodeIp, name],
  )

  const handleSetModel = useCallback(
    async (opts: { model?: string; effort?: string; service_tier?: string }) => {
      if (!writable) return
      const cur = getChatSession(key)
      const prev = { model: cur.model, effort: cur.effort, serviceTier: cur.serviceTier }
      patchChatSession(key, {
        ...(opts.model !== undefined ? { model: opts.model } : {}),
        ...(opts.effort !== undefined ? { effort: opts.effort } : {}),
        ...(opts.service_tier !== undefined ? { serviceTier: opts.service_tier } : {}),
      })
      try {
        await setChatModel(nodeIp, name, opts)
      } catch (err) {
        patchChatSession(key, prev)
        toast.error('切换模型配置失败', {
          description: err instanceof Error ? err.message : String(err),
        })
      }
    },
    [writable, key, nodeIp, name],
  )

  const handleCompact = useCallback(
    async (instructions?: string) => {
      if (!writable || compacting) return
      setCompacting(true)
      try {
        await compactChatSession(nodeIp, name, instructions)
        toast.success('已发起上下文压缩')
      } catch (err) {
        toast.error('上下文压缩失败', {
          description: err instanceof Error ? err.message : String(err),
        })
      } finally {
        setCompacting(false)
      }
    },
    [writable, compacting, nodeIp, name],
  )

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

  const assistantTurnsByGroup = useMemo<
    Array<{
      items: AssistantItem[]
      fileChanges: FileChangeEvent[]
      durationMs?: number
      lastAssistantMsgItemIdx: number
    } | null>
  >(() => {
    const out: Array<{
      items: AssistantItem[]
      fileChanges: FileChangeEvent[]
      durationMs?: number
      lastAssistantMsgItemIdx: number
    } | null> = []
    let prevTaskList: TaskListEvent | undefined
    for (const group of groups) {
      if (group.kind !== 'assistant') {
        out.push(null)
      } else {
        const grouped = groupConsecutiveItems(group.events, prevTaskList)
        prevTaskList = grouped.lastTaskList
        const fileChanges: FileChangeEvent[] = []
        for (const ev of group.events) {
          if (ev.type === 'file_change') fileChanges.push(ev)
        }
        let lastAssistantMsgItemIdx = -1
        for (let i = grouped.items.length - 1; i >= 0; i--) {
          const it = grouped.items[i]
          if (
            it.kind === 'event' &&
            it.event.type === 'assistant_message' &&
            it.event.text.trim().length > 0
          ) {
            lastAssistantMsgItemIdx = i
            break
          }
        }
        out.push({
          items: grouped.items,
          fileChanges,
          durationMs: group.durationMs,
          lastAssistantMsgItemIdx,
        })
      }
    }
    return out
  }, [groups])

  const lastUserGroupIdx = useMemo(() => {
    for (let i = groups.length - 1; i >= 0; i--) {
      if (groups[i].kind === 'user') return i
    }
    return -1
  }, [groups])

  // ---- Long-conversation navigation: Thread Find (Cmd+F) + Timeline Minimap ----
  const [findOpen, setFindOpen] = useState(false)
  const [findQuery, setFindQuery] = useState('')
  const [findIdx, setFindIdx] = useState(0)
  const [activeTurnKey, setActiveTurnKey] = useState<string | null>(null)

  useEffect(() => {
    if (!active || !visible) return
    const onKeyDown = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && !e.shiftKey && !e.altKey && e.key.toLowerCase() === 'f') {
        e.preventDefault()
        setFindOpen(true)
      }
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [active, visible])

  const groupSearchText = useMemo(() => {
    return groups.map((g) => {
      if (g.kind === 'user') return g.text.toLowerCase()
      const chunks: string[] = []
      for (const ev of g.events) {
        if (ev.type === 'assistant_message' || ev.type === 'assistant_delta' || ev.type === 'thinking') {
          chunks.push(ev.text)
        } else if (ev.type === 'tool_start') {
          chunks.push(ev.name, typeof ev.input === 'string' ? ev.input : JSON.stringify(ev.input ?? ''))
        } else if (ev.type === 'file_change') {
          chunks.push(ev.path)
        } else if (ev.type === 'error') {
          chunks.push(ev.message)
        } else if (ev.type === 'notice') {
          chunks.push(ev.label, ev.detail || '')
        }
      }
      return chunks.join('\n').toLowerCase()
    })
  }, [groups])

  const matchedTurnKeys = useMemo(() => {
    const q = findQuery.trim().toLowerCase()
    if (!q) return [] as string[]
    const hits: string[] = []
    for (let i = 0; i < groups.length; i++) {
      if (groupSearchText[i]?.includes(q)) {
        hits.push(groups[i].key)
      }
    }
    return hits
  }, [findQuery, groups, groupSearchText])

  const matchedTurnSet = useMemo(() => new Set(matchedTurnKeys), [matchedTurnKeys])
  const clampedFindIdx =
    matchedTurnKeys.length > 0 ? Math.min(findIdx, matchedTurnKeys.length - 1) : 0
  const activeMatchedTurnKey =
    matchedTurnKeys.length > 0 ? matchedTurnKeys[clampedFindIdx] : null

  const jumpToTurn = useCallback((turnKey: string) => {
    const container = scrollRef.current
    if (!container) return
    const target = container.querySelector<HTMLElement>(`[data-turn-key="${CSS.escape(turnKey)}"]`)
    if (!target) return
    target.scrollIntoView({ behavior: 'smooth', block: 'center' })
    setActiveTurnKey(turnKey)
  }, [])

  useEffect(() => {
    if (findOpen && activeMatchedTurnKey) {
      jumpToTurn(activeMatchedTurnKey)
    }
  }, [findOpen, activeMatchedTurnKey, jumpToTurn])

  const minimapEntries = useMemo<MinimapEntry[]>(() => {
    const out: MinimapEntry[] = []
    let userCounter = 0
    for (let idx = 0; idx < groups.length; idx++) {
      const g = groups[idx]
      if (g.kind === 'user') {
        userCounter += 1
        const snippet = g.text.replace(/\s+/g, ' ').trim()
        out.push({
          key: g.key,
          turnNum: userCounter,
          kind: 'user',
          label: snippet.slice(0, 48) || `第 ${userCounter} 轮`,
          time: fmtTime(g.ts),
          tone: 'normal',
          matched: matchedTurnSet.has(g.key),
        })
        continue
      }
      const hasErr = g.events.some((e) => e.type === 'error')
      const hasWarn = g.events.some(
        (e) =>
          (e.type === 'permission_request' && !e.resolved) ||
          (e.type === 'question' && !e.answered),
      )
      const firstText = g.events.find(
        (e) => e.type === 'assistant_message' && e.text.trim().length > 0,
      )
      const label =
        firstText && firstText.type === 'assistant_message'
          ? firstText.text.replace(/\s+/g, ' ').trim().slice(0, 48)
          : `回复 #${idx + 1}`
      out.push({
        key: g.key,
        turnNum: Math.max(1, userCounter),
        kind: 'assistant',
        label,
        time: fmtTime(g.ts),
        tone: hasErr ? 'error' : hasWarn ? 'warn' : 'normal',
        matched: matchedTurnSet.has(g.key),
      })
    }
    return out
  }, [groups, matchedTurnSet])

  const updateActiveTurnFromScroll = useCallback(() => {
    const el = scrollRef.current
    if (!el || groups.length < 3) return
    const mid = el.getBoundingClientRect().top + el.clientHeight * 0.35
    const nodes = el.querySelectorAll<HTMLElement>('[data-turn-key]')
    let best: string | null = null
    for (const node of nodes) {
      const r = node.getBoundingClientRect()
      if (r.top <= mid) {
        best = node.dataset.turnKey || null
      } else {
        break
      }
    }
    if (best) setActiveTurnKey(best)
  }, [groups.length])

  const isEmptyUnbound =
    !session.loading &&
    groups.length === 0 &&
    !session.pendingText &&
    (isTerminalOnly || session.transcriptBound === false)

  const showUpgradeHint = Boolean(session.error && isRemoteUpgradeError(session.error))
  const showScrollBtn = !session.pinnedBottom && visible && session.initialized && !session.loading

  const pillText = [providerLabel, runtimeLabel].filter(Boolean).join(' · ')
  const structuredSupported = providerCaps.supports_structured
  const canShowHandoff = writable && providerCaps.supports_handoff
  const hasSessionId = Boolean(effectiveProviderSessionId)
  const canResumeStructured = structuredSupported && effectiveRuntime !== 'structured' && hasSessionId
  const canForkStructured = providerCaps.supports_fork && hasSessionId
  const canHandoffToTmux = effectiveRuntime === 'structured' && hasSessionId
  const hasUsageMetric = Boolean(
    effectiveContextPct != null ||
      session.usage.latestContextPct != null ||
      session.usage.inputTokens +
        session.usage.outputTokens +
        session.usage.cacheReadTokens +
        session.usage.cacheWriteTokens >
        0,
  )

  return (
    <div className="bg-chat-canvas absolute inset-0 flex min-w-0 flex-col overflow-hidden">
      {/* Message stream — fills entire pane cleanly with floating top-corner HUD */}
      <div ref={streamWrapRef} className="relative min-h-0 flex-1">
        {/* Floating Top-Corner HUD: Session provenance (left) + Context telemetry & view/session menu (right) */}
        <div className="pointer-events-none absolute top-2.5 right-3 left-3 z-20 flex items-center justify-between gap-2 select-none">
          {/* Top-left: Session binding provenance & foreground process warning */}
          <div className="pointer-events-auto flex min-w-0 items-center gap-1.5">
            {pillText && (
              <BindingBadge
                provider={effectiveProvider}
                runtime={effectiveRuntime}
                providerSessionId={effectiveProviderSessionId}
                bindingSource={session.bindingSource}
                bindingVerified={session.bindingVerified}
                paneId={session.paneId}
                sessionTitle={session.sessionTitle}
                subagentCount={session.subagents.length}
                side="bottom"
                align="start"
                trigger={
                  <button
                    type="button"
                    data-chat-binding-badge=""
                    className="inline-flex h-7 max-w-[190px] items-center gap-1.5 rounded-full border border-border/55 bg-chat-canvas/85 px-2.5 text-[11.5px] text-chat-foreground-faint shadow-2xs backdrop-blur-md transition-colors hover:bg-accent/80 hover:text-chat-foreground dark:border-white/[0.08] dark:bg-[#111115]/80"
                    title={session.bindingSource ? `${pillText} · 查看会话绑定详情` : pillText}
                  >
                    {isBusy ? (
                      <span className="relative inline-block size-1.5 shrink-0 rounded-full bg-[var(--st-busy)] text-[var(--st-busy)] kore-pulse" />
                    ) : isWaiting ? (
                      <span className="relative inline-block size-1.5 shrink-0 rounded-full bg-[var(--st-waiting)] kore-blink" />
                    ) : session.bindingVerified === true ? (
                      <ShieldCheck className="size-3 shrink-0 text-[var(--ok)]/85" />
                    ) : session.bindingVerified === false ? (
                      <ShieldQuestion className="size-3 shrink-0 text-[var(--warn)]" />
                    ) : (
                      <Link2 className="size-3 shrink-0 opacity-60" />
                    )}
                    <span className="truncate font-medium">{pillText}</span>
                  </button>
                }
              />
            )}

            {session.away?.cmd && (
              <span
                className="inline-flex h-7 max-w-[150px] items-center gap-1 rounded-full border border-[var(--warn)]/30 bg-[var(--warn-bg)]/85 px-2.5 font-mono text-[11px] text-[var(--warn)] shadow-2xs backdrop-blur-md"
                title={`终端前台运行: ${session.away.cmd}`}
              >
                <Terminal className="size-3 shrink-0" />
                <span className="truncate">{session.away.cmd}</span>
              </span>
            )}
          </div>

          {/* Top-right: Unified frosted telemetry + search + view/handoff options capsule */}
          <div className="pointer-events-auto inline-flex h-7 shrink-0 items-center rounded-full border border-border/55 bg-chat-canvas/85 shadow-2xs backdrop-blur-md dark:border-white/[0.08] dark:bg-[#111115]/80">
            {hasUsageMetric && (
              <ContextUsageRing
                contextPct={effectiveContextPct}
                usage={session.usage}
                side="bottom"
                align="end"
              />
            )}

            <Hint label="搜索对话" shortcut="⌘F" side="bottom">
              <button
                type="button"
                aria-label="在对话中搜索"
                onClick={() => setFindOpen((v) => !v)}
                className={cn(
                  'flex size-7 shrink-0 items-center justify-center rounded-full transition-colors',
                  findOpen
                    ? 'bg-foreground/[0.09] text-chat-foreground'
                    : 'text-chat-foreground-faint hover:bg-foreground/[0.07] hover:text-chat-foreground',
                )}
              >
                <Search className="size-3.5" strokeWidth={1.85} />
              </button>
            </Hint>

            <DropdownMenu>
              <Hint label="对话选项" side="bottom">
                <DropdownMenuTrigger asChild>
                  <button
                    type="button"
                    aria-label="对话选项"
                    className="flex size-7 shrink-0 items-center justify-center rounded-full text-chat-foreground-faint transition-colors hover:bg-foreground/[0.07] hover:text-chat-foreground"
                  >
                    {handoffing ? (
                      <Loader2 className="size-3.5 animate-spin" />
                    ) : (
                      <Ellipsis className="size-3.5" strokeWidth={1.85} />
                    )}
                  </button>
                </DropdownMenuTrigger>
              </Hint>
              <DropdownMenuContent side="bottom" align="end" sideOffset={8} className="w-52">
                <DropdownMenuLabel>视图显示</DropdownMenuLabel>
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

                {canShowHandoff && (
                  <>
                    <DropdownMenuSeparator />
                    <DropdownMenuLabel>运行时交接</DropdownMenuLabel>
                    {!hasSessionId && (
                      <p className="px-2.5 pb-1 text-[11px] leading-snug text-muted-foreground">
                        完成首轮对话并绑定会话后即可交接
                      </p>
                    )}
                    {effectiveRuntime !== 'structured' && (
                      <DropdownMenuItem
                        disabled={handoffing || !canResumeStructured}
                        onSelect={() => void handleHandoff('structured', 'resume')}
                      >
                        <MessageSquare className="size-3.5" />
                        <span>继续为原生对话</span>
                      </DropdownMenuItem>
                    )}
                    {structuredSupported && (
                      <DropdownMenuItem
                        disabled={handoffing || !canForkStructured}
                        onSelect={() => void handleHandoff('structured', 'fork')}
                      >
                        <GitFork className="size-3.5" />
                        <span>Fork 原生对话</span>
                      </DropdownMenuItem>
                    )}
                    {effectiveRuntime === 'structured' && (
                      <DropdownMenuItem
                        disabled={handoffing || !canHandoffToTmux}
                        onSelect={() => void handleHandoff('tmux', 'resume')}
                      >
                        <Terminal className="size-3.5" />
                        <span>交接到终端</span>
                      </DropdownMenuItem>
                    )}
                  </>
                )}

                <DropdownMenuSeparator />
                {session.hasMore && (
                  <DropdownMenuItem disabled={session.loadingMore} onSelect={() => void loadOlder()}>
                    {session.loadingMore ? (
                      <Loader2 className="size-3.5 animate-spin" />
                    ) : (
                      <ChevronUp className="size-3.5" />
                    )}
                    <span>加载更早消息</span>
                  </DropdownMenuItem>
                )}
                <DropdownMenuItem onSelect={() => void loadInitialHistory(true)}>
                  <RotateCw className={cn('size-3.5', session.loading && 'animate-spin')} />
                  <span>刷新对话</span>
                </DropdownMenuItem>
              </DropdownMenuContent>
            </DropdownMenu>
          </div>
        </div>

        {/* Floating Thread Find bar (Cmd+F) */}
        <ThreadFindBar
          open={findOpen}
          query={findQuery}
          matchCount={matchedTurnKeys.length}
          activeIndex={clampedFindIdx}
          onQueryChange={(q) => {
            setFindQuery(q)
            setFindIdx(0)
          }}
          onPrev={() =>
            setFindIdx((i) =>
              matchedTurnKeys.length > 0
                ? (i - 1 + matchedTurnKeys.length) % matchedTurnKeys.length
                : 0,
            )
          }
          onNext={() =>
            setFindIdx((i) => (matchedTurnKeys.length > 0 ? (i + 1) % matchedTurnKeys.length : 0))
          }
          onClose={() => {
            setFindOpen(false)
            setFindQuery('')
          }}
        />

        {/* Floating Assistant Text Selection -> Quote/Annotate toolbar */}
        <AssistantSelectionToolbar
          containerRef={streamWrapRef}
          onQuote={handleQuoteExcerpt}
          disabled={!writable}
        />

        {/* Right-edge Timeline Minimap & Turn Directory */}
        <TimelineMinimap
          entries={minimapEntries}
          activeKey={activeTurnKey}
          onJump={jumpToTurn}
        />

        <div
          ref={scrollRef}
          onScroll={() => {
            handleScroll()
            updateActiveTurnFromScroll()
          }}
          className="scrollbar-sleek chat-scroll-fade absolute inset-0 overflow-y-auto px-4 pt-12 pb-6 sm:px-8"
        >
          <div ref={contentRef} className="mx-auto flex w-full max-w-[46rem] flex-col gap-5">
            {/* Load older messages pill */}
            {session.hasMore && (
              <div className="flex justify-center">
                <button
                  type="button"
                  disabled={session.loadingMore}
                  onClick={loadOlder}
                  className="inline-flex h-7 items-center gap-1.5 rounded-full border border-border/70 bg-chat-composer-surface/80 px-3 text-xs text-chat-foreground-faint transition-colors hover:bg-accent hover:text-chat-foreground disabled:opacity-50"
                >
                  {session.loadingMore ? (
                    <>
                      <Loader2 className="size-3 animate-spin" />
                      <span>加载中…</span>
                    </>
                  ) : (
                    <>
                      <ChevronUp className="size-3.5" />
                      <span>加载更早消息</span>
                    </>
                  )}
                </button>
              </div>
            )}

            {/* Fetch error / remote node upgrade notice */}
            {session.error && (
              <div className="rounded-xl border border-destructive/25 bg-destructive/5 px-4 py-3 text-xs text-chat-foreground">
                <div className="flex items-start gap-2.5">
                  <AlertTriangle className="mt-0.5 size-4 shrink-0 text-destructive" />
                  <div className="min-w-0 flex-1">
                    <div className="font-medium text-chat-foreground-strong">
                      {showUpgradeHint ? '远端节点需要升级以支持对话视图' : '加载对话时出错'}
                    </div>
                    <div className="mt-1 break-words text-chat-foreground-faint">
                      {session.error}
                    </div>
                    <div className="mt-2.5 flex flex-wrap items-center gap-2">
                      <Button
                        type="button"
                        size="sm"
                        variant="outline"
                        onClick={() => loadInitialHistory(true)}
                        className="h-7 gap-1.5 rounded-lg text-xs"
                      >
                        <RotateCw className="size-3" />
                        重试
                      </Button>
                      <Button
                        type="button"
                        size="sm"
                        variant="ghost"
                        onClick={onSwitchToTerminal}
                        className="h-7 gap-1.5 rounded-lg text-xs text-chat-foreground-faint hover:text-chat-foreground"
                      >
                        <Terminal className="size-3" />
                        切换到终端视图
                      </Button>
                    </div>
                  </div>
                </div>
              </div>
            )}

            {/* Initial loading state */}
            {session.loading && groups.length === 0 && (
              <div className="flex flex-col items-center justify-center gap-2.5 py-20 text-xs text-chat-foreground-faint">
                <Loader2 className="size-4 animate-spin" />
                <span>正在加载对话…</span>
              </div>
            )}

            {/* Calm minimal empty / unbound state (no chunky bordered box) */}
            {isEmptyUnbound && !session.error && (
              <div className="mx-auto my-20 flex max-w-sm flex-col items-center text-center">
                <div className="mb-3 flex size-9 items-center justify-center rounded-full bg-muted/70 text-chat-foreground-faint">
                  <Terminal className="size-4" />
                </div>
                <h3 className="text-[14px] font-medium text-chat-foreground-strong">
                  {isTerminalOnly
                    ? `当前是普通 ${providerCaps.label || 'Shell'} 会话`
                    : '暂未关联到结构化对话记录'}
                </h3>
                <p className="mt-1.5 text-xs leading-relaxed text-chat-foreground-faint">
                  {isTerminalOnly
                    ? '普通终端会话没有结构化对话流，可直接切到终端视图操作。'
                    : 'Agent 尚未开始第一轮对话，或 transcript 尚未绑定。可切到终端查看实时画面，或直接发送首条消息。'}
                </p>
                <div className="mt-4 flex flex-wrap items-center justify-center gap-2">
                  <Button
                    type="button"
                    size="sm"
                    onClick={onSwitchToTerminal}
                    className="h-8 gap-1.5 rounded-lg bg-foreground px-3.5 text-xs text-background hover:bg-foreground/90"
                  >
                    <Terminal className="size-3.5" />
                    切换到终端视图
                  </Button>
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    onClick={() => loadInitialHistory(true)}
                    className="h-8 gap-1.5 rounded-lg px-3 text-xs"
                  >
                    <RotateCw className="size-3" />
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
                <div className="mx-auto my-20 flex max-w-xs flex-col items-center text-center">
                  <MessageSquare className="mb-2.5 size-6 text-chat-foreground-faint/50" />
                  <p className="text-[14px] font-medium text-chat-foreground-strong">开始新对话</p>
                  <p className="mt-1 text-xs leading-relaxed text-chat-foreground-faint">
                    在下方输入框发送消息，回复、工具调用与文件变更会在此实时呈现。
                  </p>
                </div>
              )}

            {/* Grouped turns */}
            {groups.map((group, groupIdx) => {
              const isOlderTurn = groupIdx < groups.length - 8
              const virtCls = isOlderTurn
                ? '[content-visibility:auto] [contain-intrinsic-size:auto_140px]'
                : undefined

              if (group.kind === 'user') {
                const isUnsentDraftBubble =
                  showTerminalDraft &&
                  groupIdx === lastUserGroupIdx &&
                  group.text.trim() === trimmedTerminalDraft
                const isFindActive = findOpen && activeMatchedTurnKey === group.key
                const isFindMatched = findOpen && matchedTurnSet.has(group.key)
                return (
                  <div
                    key={group.key}
                    data-turn-key={group.key}
                    className={cn(
                      'group/user flex flex-col items-end gap-1 rounded-2xl transition-shadow',
                      isFindActive && 'ring-2 ring-[var(--warn)]/70 ring-offset-2 ring-offset-chat-canvas',
                      !isFindActive && isFindMatched && 'ring-1 ring-[var(--warn)]/35',
                      virtCls,
                    )}
                  >
                    <div
                      className={cn(
                        'min-w-0 max-w-[82%] rounded-[20px] border border-chat-user-border bg-chat-user-surface px-4 py-2.5 text-[14.5px] leading-[1.6] whitespace-pre-wrap break-words text-chat-foreground-strong',
                        isUnsentDraftBubble && 'border-dashed opacity-60',
                      )}
                    >
                      {group.text}
                      {group.media && group.media.length > 0 && (
                        <MediaGallery
                          media={group.media}
                          className={group.text ? 'mt-2' : undefined}
                        />
                      )}
                      {group.attachments && group.attachments.length > 0 && (
                        <div className="mt-2 flex flex-wrap gap-1.5">
                          {group.attachments.map((att, idx) => (
                            <span
                              key={idx}
                              className="rounded-md border border-chat-inline-code-border bg-chat-inline-code-surface px-2 py-0.5 font-mono text-xs text-chat-foreground-faint"
                            >
                              {String(att.name || att.path || att.type || `附件 ${idx + 1}`)}
                            </span>
                          ))}
                        </div>
                      )}
                    </div>
                    {(isUnsentDraftBubble || group.ts > 0) && (
                      <div
                        className={cn(
                          'flex items-center gap-1.5 px-1 transition-opacity',
                          !isUnsentDraftBubble &&
                            'opacity-0 group-hover/user:opacity-100 touch:opacity-100',
                        )}
                      >
                        {isUnsentDraftBubble && (
                          <span className="rounded bg-muted px-1.5 py-0.5 text-[11px] text-chat-foreground-faint">
                            终端未发送
                          </span>
                        )}
                        {group.ts > 0 && (
                          <span className="text-xs tabular-nums text-chat-foreground-faint">
                            {fmtTime(group.ts)}
                          </span>
                        )}
                      </div>
                    )}
                  </div>
                )
              }

              const turnData = assistantTurnsByGroup[groupIdx]
              const assistantItems = turnData?.items ?? []
              const turnFileChanges = turnData?.fileChanges ?? []
              const turnDurationLabel = fmtDuration(turnData?.durationMs)
              const lastAssistantMsgItemIdx = turnData?.lastAssistantMsgItemIdx ?? -1
              const isLastGroup = groupIdx === groups.length - 1

              const isFindActive = findOpen && activeMatchedTurnKey === group.key
              const isFindMatched = findOpen && matchedTurnSet.has(group.key)

              return (
                <div
                  key={group.key}
                  data-turn-key={group.key}
                  className={cn(
                    'flex min-w-0 flex-col gap-2 rounded-2xl transition-shadow',
                    isFindActive &&
                      'bg-[var(--warn-bg)]/20 p-2 -mx-2 ring-2 ring-[var(--warn)]/65',
                    !isFindActive &&
                      isFindMatched &&
                      'bg-[var(--warn-bg)]/10 p-1.5 -mx-1.5 ring-1 ring-[var(--warn)]/30',
                    virtCls,
                  )}
                >
                    {assistantItems.map((item, itemIdx) => {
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
                      if (item.kind === 'subagent_group') {
                        return (
                          <SubagentRunCard
                            key={item.key}
                            agents={item.agents}
                            onOpenSubagent={(aid) => setActiveSubagentId(aid)}
                          />
                        )
                      }
                      const ev = item.event
                      const isFinalItemInStream =
                        isLastGroup && itemIdx === assistantItems.length - 1 && !isBusy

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
                        case 'assistant_message': {
                          const showFooter = ev.type === 'assistant_message' && ev.text.trim().length > 0
                          const showTurnDuration =
                            itemIdx === lastAssistantMsgItemIdx && turnDurationLabel.length > 0
                          const metaParts = [
                            ev.ts > 0 ? fmtTime(ev.ts) : '',
                            ev.type === 'assistant_message' ? ev.model || '' : '',
                            showTurnDuration ? `耗时 ${turnDurationLabel}` : '',
                          ].filter(Boolean)
                          return (
                            <div
                              key={ev.id}
                              data-kore-assistant-msg=""
                              className="group/msg relative max-w-full select-text text-[14.5px] leading-[1.7] text-chat-foreground"
                            >
                              <MarkdownMessage content={ev.text} />
                              {showFooter && (
                                <div
                                  className={cn(
                                    'mt-1 flex items-center gap-1.5 select-none transition-opacity',
                                    !isFinalItemInStream &&
                                      'opacity-0 group-hover/msg:opacity-100 group-focus-within/msg:opacity-100 touch:opacity-100',
                                  )}
                                >
                                  <CopyMessageButton text={ev.text} />
                                  {writable && (
                                    <button
                                      type="button"
                                      onClick={() => handleQuoteExcerpt(ev.text.slice(0, 600))}
                                      aria-label="引用此回复"
                                      title="引用此回复到输入框"
                                      className="inline-flex h-6 items-center gap-1 rounded-md px-1.5 text-xs text-chat-foreground-faint transition-colors hover:bg-accent hover:text-chat-foreground"
                                    >
                                      <MessageSquareQuote className="size-3.5" />
                                    </button>
                                  )}
                                  {metaParts.length > 0 && (
                                    <span className="text-xs tabular-nums text-chat-foreground-faint">
                                      {metaParts.join(' · ')}
                                    </span>
                                  )}
                                </div>
                              )}
                            </div>
                          )
                        }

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
                          return (
                            <DiffCard
                              key={ev.id}
                              event={ev}
                              hunks={ev.hunks}
                              onOpenFile={onOpenFile}
                            />
                          )

                        case 'background_task':
                          return (
                            <BackgroundTaskRow
                              key={ev.id}
                              event={ev}
                              onOpenFile={onOpenFile}
                            />
                          )

                        case 'task_list':
                          return (
                            <TaskListCard
                              key={ev.id}
                              event={ev}
                              previous={item.prevTaskList}
                              presentation="inline"
                            />
                          )

                        case 'agent_message':
                          return (
                            <AgentMessageRow
                              key={ev.id}
                              event={ev}
                              onOpenSubagent={(aid) => setActiveSubagentId(aid)}
                            />
                          )

                        case 'plan_review':
                          return (
                            <PlanReviewCard
                              key={ev.id}
                              event={ev}
                              writable={writable}
                              submitting={Boolean(ev.request_id && resolvingReqId === ev.request_id)}
                              onRespond={(reqId, decision, optionId, feedback) =>
                                handlePermission(
                                  reqId,
                                  decision,
                                  optionId,
                                  feedback,
                                  ev.response_capability,
                                )
                              }
                            />
                          )

                        case 'notice':
                          return (
                            <NoticeRow
                              key={ev.id}
                              event={ev}
                              onContinue={
                                writable && !isBusy ? () => void handleSend('continue') : undefined
                              }
                            />
                          )

                        case 'question':
                          return (
                            <QuestionCard
                              key={ev.id}
                              event={ev}
                              submitting={
                                ev.request_id
                                  ? resolvingReqId === ev.request_id
                                  : session.sending
                              }
                              onAnswer={
                                writable && !ev.answered
                                  ? (answerText, answers) =>
                                      handleQuestionAnswer(ev, answerText, answers)
                                  : undefined
                              }
                            />
                          )

                        case 'permission_request':
                          return (
                            <PermissionCard
                              key={ev.id}
                              event={ev}
                              writable={writable}
                              supportsFeedback={providerCaps.supports_feedback}
                              submitting={resolvingReqId === ev.request_id}
                              onRespond={(decision, optionId, feedback) =>
                                handlePermission(
                                  ev.request_id,
                                  decision,
                                  optionId,
                                  feedback,
                                  ev.response_capability,
                                )
                              }
                              onSwitchToTerminal={onSwitchToTerminal}
                            />
                          )

                        case 'error':
                          return (
                            <div
                              key={ev.id}
                              className="flex items-start gap-2.5 rounded-xl border border-destructive/25 bg-destructive/5 px-3.5 py-2.5 text-xs text-destructive"
                            >
                              <AlertTriangle className="mt-0.5 size-4 shrink-0" />
                              <div className="min-w-0 flex-1">
                                <div className="font-medium">
                                  {ev.code ? `错误 (${ev.code})` : '执行错误'}
                                </div>
                                <div className="mt-0.5 whitespace-pre-wrap break-words opacity-90">
                                  {ev.message}
                                </div>
                              </div>
                            </div>
                          )

                        default:
                          return null
                      }
                    })}
                    {turnFileChanges.length >= 2 && (
                      <TurnDiffRollup changes={turnFileChanges} onOpenFile={onOpenFile} />
                    )}
                    {turnDurationLabel && lastAssistantMsgItemIdx === -1 && (
                      <div className="px-0.5 text-xs tabular-nums text-chat-foreground-faint select-none">
                        耗时 {turnDurationLabel}
                      </div>
                    )}
                </div>
              )
            })}

            {/* Optimistic pending user message */}
            {session.pendingText && (
              <div className="flex flex-col items-end gap-1">
                <div className="min-w-0 max-w-[82%] rounded-[20px] border border-dashed border-chat-user-border bg-chat-user-surface/75 px-4 py-2.5 text-[14.5px] leading-[1.6] whitespace-pre-wrap break-words text-chat-foreground-strong opacity-85">
                  {session.pendingText}
                </div>
                <span className="inline-flex items-center gap-1 px-1 text-xs text-chat-foreground-faint">
                  <Clock className="size-3.5" />
                  已发送，等待同步…
                </span>
              </div>
            )}

            {/* Calm inline shimmer working activity line */}
            {(session.spinner || isBusy) && (
              <div className="flex items-center gap-2 py-1 text-xs text-chat-foreground-faint">
                <span className="relative inline-block size-1.5 shrink-0 rounded-full bg-[var(--st-busy)] text-[var(--st-busy)] kore-pulse" />
                <span className="shimmer min-w-0 truncate font-medium text-chat-foreground">
                  ✻ {session.spinner ? session.spinner.verb : session.statusDetail || '正在生成…'}
                </span>
                {session.spinner?.meta && (
                  <span className="shrink-0 font-mono text-[11px] tabular-nums text-chat-foreground-faint">
                    ({session.spinner.meta})
                  </span>
                )}
              </div>
            )}
          </div>
        </div>

        {/* Floating scroll-to-bottom translucent pill */}
        {showScrollBtn && (
          <button
            type="button"
            onClick={scrollToBottom}
            aria-label="回到底部"
            className="absolute bottom-3 left-1/2 z-20 inline-flex -translate-x-1/2 items-center gap-1.5 rounded-full border border-border bg-chat-composer-surface/95 px-3.5 py-1.5 text-xs font-medium text-chat-foreground shadow-md backdrop-blur-md transition-colors hover:bg-accent"
          >
            <ArrowDown className="size-3.5" />
            <span>回到底部</span>
          </button>
        )}
      </div>

      {/* Non-destructive dormant banner (ChatView counterpart to TerminalView) */}
      {isDormant && (
        <div
          role="status"
          aria-live="polite"
          className="mx-auto mb-2 flex w-full max-w-[820px] items-center justify-between gap-3 rounded-xl border border-st-dormant/30 bg-st-dormant-bg/95 px-3.5 py-2 text-xs shadow-sm backdrop-blur-md"
        >
          <div className="flex min-w-0 items-center gap-2">
            <span className="inline-flex shrink-0 items-center gap-1.5 rounded-full bg-background/80 px-2 py-0.5 text-[10.5px] font-semibold text-st-dormant">
              <span className="inline-block size-2 rounded-full border-2 border-[var(--st-dormant)] bg-transparent" />
              已休眠
            </span>
            <span className="min-w-0 truncate text-chat-foreground">
              {effectiveProviderSessionId
                ? `宿主重启或守护进程回收后已持久化上下文，唤醒将通过 ${providerLabel || 'Agent'} 原地续接 (${effectiveProviderSessionId.slice(0, 8)})`
                : '会话已休眠，唤醒后将原地恢复并在下方继续对话'}
            </span>
          </div>
          <div className="flex shrink-0 items-center gap-1.5">
            {!isTerminalOnly && effectiveRuntime !== 'structured' && (
              <button
                type="button"
                onClick={onSwitchToTerminal}
                className="inline-flex min-h-[26px] items-center gap-1 rounded-full border border-border/70 bg-background/70 px-2.5 py-1 text-[11px] font-medium text-chat-foreground transition-colors hover:bg-accent"
              >
                <Terminal className="size-3" />
                <span>查看终端</span>
              </button>
            )}
            {writable ? (
              <button
                type="button"
                disabled={waking || wakeSending}
                onClick={() => void handleWakeSession()}
                className="inline-flex min-h-[26px] items-center gap-1.5 rounded-full bg-st-dormant px-3 py-1 text-[11px] font-medium text-background transition-opacity hover:opacity-90 disabled:opacity-70"
              >
                {waking ? <Loader2 className="size-3 animate-spin" /> : <RotateCw className="size-3" />}
                <span>{waking ? '正在唤醒…' : '唤醒会话'}</span>
              </button>
            ) : (
              <span className="text-[11px] text-chat-foreground-faint">只读模式</span>
            )}
          </div>
        </div>
      )}

      {/* Docked floating composer */}
      <ChatComposer
        sessionKey={key}
        nodeIp={nodeIp}
        cwd={rosterSession?.live_cwd || rosterSession?.cwd || ''}
        draft={session.draft}
        onDraftChange={(text) => setDraft(key, text)}
        onSend={handleSend}
        onEnqueue={handleEnqueue}
        onSteer={handleSteer}
        onCancel={handleCancel}
        onSwitchToTerminal={onSwitchToTerminal}
        writable={writable}
        busy={isBusy}
        waiting={isWaiting}
        sending={session.sending || waking || wakeSending}
        cancelling={cancelling}
        provider={effectiveProvider}
        runtime={effectiveRuntime}
        providerCaps={providerCaps}
        providerLabel={providerLabel}
        model={effectiveModel}
        effort={effectiveEffort}
        serviceTier={effectiveServiceTier}
        permissionMode={session.permissionMode}
        runtimeMode={effectiveRuntimeMode}
        interactionMode={effectiveInteractionMode}
        availableModels={availableModels}
        availableModes={availableModes}
        onSetRuntimeMode={handleSetRuntimeMode}
        onSetInteractionMode={handleSetInteractionMode}
        onSetModel={handleSetModel}
        onCompact={handleCompact}
        compacting={compacting}
        queuedItems={session.queue}
        queueBusyId={queueBusyId}
        onSteerQueuedItem={handleSteerQueuedItem}
        onEditQueuedItem={handleEditQueuedItem}
        onMoveQueuedItem={handleMoveQueuedItem}
        onDeleteQueuedItem={handleDeleteQueuedItem}
        onClearQueue={handleClearQueue}
        subagents={session.subagents}
        activeBackgroundTasks={session.activeBackgroundTasks}
        latestTaskList={session.latestTaskList}
        onOpenSubagent={(aid) => setActiveSubagentId(aid)}
        promptScreen={session.promptScreen}
        promptSubmitting={promptSubmitting}
        onPromptOption={handlePromptScreenOption}
        terminalDraft={session.terminalDraft}
        draftActionBusy={draftActionBusy}
        onSendTerminalDraft={handleSendTerminalDraft}
        onPullTerminalDraft={handlePullTerminalDraft}
        onClearTerminalDraft={handleClearTerminalDraft}
      />

      {/* Slide-over Subagent Inspection Sheet */}
      {activeSubagentId && (
        <SubagentSheet
          nodeIp={nodeIp}
          sessionName={name}
          pane={pane}
          agentId={activeSubagentId}
          subagents={session.subagents}
          onSelectAgent={(aid) => setActiveSubagentId(aid)}
          onClose={() => setActiveSubagentId(null)}
        />
      )}
    </div>
  )
}
