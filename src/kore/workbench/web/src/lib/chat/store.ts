import { useSyncExternalStore } from 'react'
import type {
  ChatAwayInfo,
  ChatDeltaResponse,
  ChatEvent,
  ChatHistoryResponse,
  ChatPromptScreen,
  ChatSpinnerInfo,
  PermissionRequestEvent,
  ToolResultEvent,
} from './events'

export interface ChatUsageSummary {
  inputTokens: number
  outputTokens: number
  cacheReadTokens: number
  cacheWriteTokens: number
  costUsd: number
  hasCost: boolean
  model?: string
}

export interface ChatSessionState {
  events: ChatEvent[]
  toolResults: Record<string, ToolResultEvent>
  usage: ChatUsageSummary
  status: string
  statusDetail: string
  initialized: boolean
  loading: boolean
  loadingMore: boolean
  error: string | null
  transcriptBound: boolean | null
  provider: string
  runtime: string
  providerSessionId: string
  hasMore: boolean
  nextBeforeOffset: number | null
  endOffset: number
  inode: number
  lastSeq: number
  sending: boolean
  // Live tmux/runtime telemetry
  spinner: ChatSpinnerInfo | null
  terminalDraft: string
  promptScreen: ChatPromptScreen | null
  contextPct: number | null
  permissionMode: string
  away: ChatAwayInfo | null
  // Preserved across Chat <-> Terminal view switches
  draft: string
  scrollTop: number | null
  pinnedBottom: boolean
  pendingText: string | null
}

const EMPTY_USAGE: ChatUsageSummary = Object.freeze({
  inputTokens: 0,
  outputTokens: 0,
  cacheReadTokens: 0,
  cacheWriteTokens: 0,
  costUsd: 0,
  hasCost: false,
})

const EMPTY_STATE: ChatSessionState = Object.freeze({
  events: [],
  toolResults: {},
  usage: EMPTY_USAGE,
  status: 'idle',
  statusDetail: '',
  initialized: false,
  loading: false,
  loadingMore: false,
  error: null,
  transcriptBound: null,
  provider: '',
  runtime: '',
  providerSessionId: '',
  hasMore: false,
  nextBeforeOffset: null,
  endOffset: 0,
  inode: 0,
  lastSeq: 0,
  sending: false,
  spinner: null,
  terminalDraft: '',
  promptScreen: null,
  contextPct: null,
  permissionMode: '',
  away: null,
  draft: '',
  scrollTop: null,
  pinnedBottom: true,
  pendingText: null,
})

export function chatKey(nodeIp: string, name: string): string {
  return `${nodeIp}/${name}`
}

export function createEmptyChatState(): ChatSessionState {
  return {
    ...EMPTY_STATE,
    events: [],
    toolResults: {},
    usage: { ...EMPTY_USAGE },
  }
}

function sameMessageId(a?: string, b?: string): boolean {
  return (a || '') === (b || '')
}

/**
 * Deduplicate events by `id` and fold streaming deltas (`assistant_delta`,
 * `thinking` with `delta: true`) into coherent message blocks.
 */
export function normalizeAndMergeEvents(
  existing: ChatEvent[],
  incoming: ChatEvent[],
  mode: 'append' | 'prepend',
): ChatEvent[] {
  const ordered = mode === 'prepend' ? [...incoming, ...existing] : [...existing, ...incoming]
  const seen = new Set<string>()
  const out: ChatEvent[] = []

  for (const ev of ordered) {
    if (!ev || typeof ev.id !== 'string' || !ev.id) continue
    if (seen.has(ev.id)) continue
    seen.add(ev.id)

    const prev = out.length > 0 ? out[out.length - 1] : null

    // Coalesce consecutive assistant_delta chunks for the same message
    if (ev.type === 'assistant_delta') {
      if (prev && prev.type === 'assistant_delta' && sameMessageId(prev.message_id, ev.message_id)) {
        out[out.length - 1] = {
          ...prev,
          text: prev.text + ev.text,
          seq: Math.max(prev.seq, ev.seq),
          ts: Math.max(prev.ts, ev.ts),
        }
        continue
      }
      out.push(ev)
      continue
    }

    // Finalized assistant_message supersedes an immediately preceding streaming delta
    if (ev.type === 'assistant_message') {
      if (prev && prev.type === 'assistant_delta' && sameMessageId(prev.message_id, ev.message_id)) {
        out[out.length - 1] = ev
        continue
      }
      out.push(ev)
      continue
    }

    // Coalesce streaming thinking deltas; finalized thinking replaces delta block
    if (ev.type === 'thinking') {
      if (
        ev.delta &&
        prev &&
        prev.type === 'thinking' &&
        prev.delta &&
        sameMessageId(prev.message_id, ev.message_id)
      ) {
        out[out.length - 1] = {
          ...prev,
          text: prev.text + ev.text,
          seq: Math.max(prev.seq, ev.seq),
          ts: Math.max(prev.ts, ev.ts),
        }
        continue
      }
      if (
        !ev.delta &&
        prev &&
        prev.type === 'thinking' &&
        prev.delta &&
        sameMessageId(prev.message_id, ev.message_id)
      ) {
        out[out.length - 1] = ev
        continue
      }
      out.push(ev)
      continue
    }

    // Newer permission_request with same request_id updates resolved/decision in place
    if (ev.type === 'permission_request') {
      const idx = out.findIndex(
        (item) => item.type === 'permission_request' && item.request_id === ev.request_id,
      )
      if (idx >= 0) {
        const old = out[idx] as PermissionRequestEvent
        out[idx] = {
          ...old,
          ...ev,
          resolved: ev.resolved ?? old.resolved,
          decision: ev.decision ?? old.decision,
        }
        continue
      }
      out.push(ev)
      continue
    }

    out.push(ev)
  }

  return out
}

function deriveMetadata(events: ChatEvent[], fallbackStatus: string, fallbackDetail: string) {
  const toolResults: Record<string, ToolResultEvent> = {}
  let inputTokens = 0
  let outputTokens = 0
  let cacheReadTokens = 0
  let cacheWriteTokens = 0
  let costUsd = 0
  let hasCost = false
  let model: string | undefined
  let status = fallbackStatus
  let statusDetail = fallbackDetail
  let lastSeq = 0

  for (const ev of events) {
    if (typeof ev.seq === 'number' && ev.seq > lastSeq) lastSeq = ev.seq

    if (ev.type === 'tool_result' && ev.tool_id) {
      toolResults[ev.tool_id] = ev
    } else if (ev.type === 'usage') {
      inputTokens += ev.input_tokens || 0
      outputTokens += ev.output_tokens || 0
      cacheReadTokens += ev.cache_read_tokens || 0
      cacheWriteTokens += ev.cache_write_tokens || 0
      if (typeof ev.cost_usd === 'number' && Number.isFinite(ev.cost_usd)) {
        costUsd += ev.cost_usd
        hasCost = true
      }
      if (ev.model) model = ev.model
    } else if (ev.type === 'assistant_message' && ev.model) {
      model = ev.model
    } else if (ev.type === 'status') {
      status = ev.state || status
      statusDetail = ev.detail || ''
    } else if (ev.type === 'permission_request') {
      if (!ev.resolved) {
        status = 'waiting'
        statusDetail = ev.tool_name ? `等待授权: ${ev.tool_name}` : '等待授权'
      }
    } else if (ev.type === 'assistant_delta' || ev.type === 'tool_start') {
      if (status !== 'waiting') {
        status = 'busy'
        statusDetail = ''
      }
    } else if (ev.type === 'turn_end') {
      status = 'idle'
      statusDetail = ''
    }
  }

  return {
    toolResults,
    usage: {
      inputTokens,
      outputTokens,
      cacheReadTokens,
      cacheWriteTokens,
      costUsd,
      hasCost,
      model,
    },
    status,
    statusDetail,
    lastSeq,
  }
}

function matchesPendingUserMessage(events: ChatEvent[], pendingText: string | null): boolean {
  if (!pendingText) return false
  const trimmed = pendingText.trim()
  if (!trimmed) return true
  for (let i = events.length - 1; i >= Math.max(0, events.length - 40); i--) {
    const ev = events[i]
    if (ev.type === 'user_message' && ev.text.trim() === trimmed) return true
  }
  return false
}

function sameSpinner(a: ChatSpinnerInfo | null, b: ChatSpinnerInfo | null): boolean {
  if (a === b) return true
  if (!a || !b) return false
  return a.verb === b.verb && (a.meta || '') === (b.meta || '')
}

function samePromptScreen(a: ChatPromptScreen | null, b: ChatPromptScreen | null): boolean {
  if (a === b) return true
  if (!a || !b) return false
  if (
    a.question !== b.question ||
    (a.detail || '') !== (b.detail || '') ||
    Boolean(a.setup) !== Boolean(b.setup) ||
    a.opts.length !== b.opts.length
  ) {
    return false
  }
  for (let i = 0; i < a.opts.length; i++) {
    if (a.opts[i].n !== b.opts[i].n || a.opts[i].label !== b.opts[i].label) return false
  }
  return true
}

function sameAway(a: ChatAwayInfo | null, b: ChatAwayInfo | null): boolean {
  if (a === b) return true
  if (!a || !b) return false
  return a.cmd === b.cmd && a.shell === b.shell
}

function hasActivePrompt(screen: ChatPromptScreen | null): boolean {
  return Boolean(screen && ((screen.opts && screen.opts.length > 0) || screen.setup))
}

// ---- Pure reducers / mergers -------------------------------------------------------------------

export function applyHistory(
  prev: ChatSessionState,
  resp: ChatHistoryResponse,
): ChatSessionState {
  const events = normalizeAndMergeEvents([], resp.events || [], 'append')
  const meta = deriveMetadata(events, 'idle', '')
  const bound =
    typeof resp.transcript_bound === 'boolean'
      ? resp.transcript_bound
      : events.length > 0 || resp.end_offset > 0 || resp.inode > 0
  const pendingText = matchesPendingUserMessage(events, prev.pendingText) ? null : prev.pendingText

  const spinner = resp.spinner !== undefined ? resp.spinner : null
  const terminalDraft = typeof resp.terminal_draft === 'string' ? resp.terminal_draft : ''
  const promptScreen = resp.prompt_screen !== undefined ? resp.prompt_screen : null
  const contextPct = resp.context_pct !== undefined ? resp.context_pct : null
  const permissionMode = typeof resp.permission_mode === 'string' ? resp.permission_mode : ''
  const away = resp.away !== undefined ? resp.away : null

  const status =
    typeof resp.status === 'string' && resp.status
      ? resp.status
      : hasActivePrompt(promptScreen)
        ? 'waiting'
        : spinner
          ? 'busy'
          : meta.status
  const statusDetail =
    typeof resp.status_detail === 'string'
      ? resp.status_detail
      : status === meta.status
        ? meta.statusDetail
        : ''

  return {
    ...prev,
    events,
    toolResults: meta.toolResults,
    usage: meta.usage,
    status,
    statusDetail,
    lastSeq: Math.max(prev.lastSeq, meta.lastSeq),
    initialized: resp.ok === false ? prev.initialized : true,
    loading: false,
    loadingMore: false,
    error: resp.ok === false ? resp.error || '加载对话失败' : null,
    transcriptBound: bound,
    provider: resp.provider ?? prev.provider,
    runtime: resp.runtime ?? prev.runtime,
    providerSessionId: resp.provider_session_id ?? prev.providerSessionId,
    hasMore: !!resp.has_more,
    nextBeforeOffset: resp.next_before_offset ?? null,
    endOffset: typeof resp.end_offset === 'number' ? resp.end_offset : prev.endOffset,
    inode: typeof resp.inode === 'number' ? resp.inode : prev.inode,
    spinner,
    terminalDraft,
    promptScreen,
    contextPct,
    permissionMode,
    away,
    pendingText,
  }
}

export function prependOlderHistory(
  prev: ChatSessionState,
  resp: ChatHistoryResponse,
): ChatSessionState {
  const events = normalizeAndMergeEvents(prev.events, resp.events || [], 'prepend')
  const meta = deriveMetadata(events, prev.status, prev.statusDetail)
  return {
    ...prev,
    events,
    toolResults: meta.toolResults,
    usage: meta.usage,
    lastSeq: Math.max(prev.lastSeq, meta.lastSeq),
    loadingMore: false,
    error: resp.ok === false ? resp.error || '加载历史失败' : prev.error,
    hasMore: !!resp.has_more,
    nextBeforeOffset: resp.next_before_offset ?? null,
  }
}

export function applyDeltaEvents(
  prev: ChatSessionState,
  resp: Pick<ChatDeltaResponse, 'events'> & Partial<ChatDeltaResponse>,
): ChatSessionState {
  const incoming = resp.events || []
  const baseEvents = resp.compacted ? [] : prev.events
  const events =
    incoming.length > 0 || resp.compacted
      ? normalizeAndMergeEvents(baseEvents, incoming, 'append')
      : prev.events
  const meta =
    events === prev.events
      ? {
          toolResults: prev.toolResults,
          usage: prev.usage,
          status: prev.status,
          statusDetail: prev.statusDetail,
          lastSeq: prev.lastSeq,
        }
      : deriveMetadata(events, prev.status, prev.statusDetail)

  const bound =
    typeof resp.transcript_bound === 'boolean'
      ? resp.transcript_bound
      : prev.transcriptBound === true || events.length > 0 || (resp.offset ?? 0) > 0
        ? true
        : prev.transcriptBound

  const pendingText = matchesPendingUserMessage(events, prev.pendingText) ? null : prev.pendingText

  const spinner = resp.spinner !== undefined ? resp.spinner : prev.spinner
  const terminalDraft =
    typeof resp.terminal_draft === 'string' ? resp.terminal_draft : prev.terminalDraft
  const promptScreen =
    resp.prompt_screen !== undefined ? resp.prompt_screen : prev.promptScreen
  const contextPct = resp.context_pct !== undefined ? resp.context_pct : prev.contextPct
  const permissionMode =
    typeof resp.permission_mode === 'string' ? resp.permission_mode : prev.permissionMode
  const away = resp.away !== undefined ? resp.away : prev.away

  const status =
    typeof resp.status === 'string' && resp.status
      ? resp.status
      : hasActivePrompt(promptScreen)
        ? 'waiting'
        : spinner
          ? 'busy'
          : meta.status
  const statusDetail =
    typeof resp.status_detail === 'string'
      ? resp.status_detail
      : status === meta.status
        ? meta.statusDetail
        : ''

  const initialized = resp.ok === false ? prev.initialized : true
  const provider = resp.provider ?? prev.provider
  const runtime = resp.runtime ?? prev.runtime
  const providerSessionId = resp.provider_session_id ?? prev.providerSessionId
  const endOffset = typeof resp.offset === 'number' ? resp.offset : prev.endOffset
  const inode = typeof resp.inode === 'number' ? resp.inode : prev.inode
  const lastSeq = Math.max(prev.lastSeq, meta.lastSeq)

  if (
    events === prev.events &&
    status === prev.status &&
    statusDetail === prev.statusDetail &&
    lastSeq === prev.lastSeq &&
    initialized === prev.initialized &&
    bound === prev.transcriptBound &&
    provider === prev.provider &&
    runtime === prev.runtime &&
    providerSessionId === prev.providerSessionId &&
    endOffset === prev.endOffset &&
    inode === prev.inode &&
    pendingText === prev.pendingText &&
    terminalDraft === prev.terminalDraft &&
    contextPct === prev.contextPct &&
    permissionMode === prev.permissionMode &&
    sameSpinner(spinner, prev.spinner) &&
    samePromptScreen(promptScreen, prev.promptScreen) &&
    sameAway(away, prev.away)
  ) {
    return prev
  }

  return {
    ...prev,
    events,
    toolResults: meta.toolResults,
    usage: meta.usage,
    status,
    statusDetail,
    lastSeq,
    initialized,
    transcriptBound: bound,
    provider,
    runtime,
    providerSessionId,
    endOffset,
    inode,
    spinner,
    terminalDraft,
    promptScreen,
    contextPct,
    permissionMode,
    away,
    pendingText,
  }
}

export function markPermissionResolved(
  prev: ChatSessionState,
  requestId: string,
  decision: string,
): ChatSessionState {
  let changed = false
  const events = prev.events.map((ev) => {
    if (ev.type === 'permission_request' && ev.request_id === requestId) {
      changed = true
      return { ...ev, resolved: true, decision }
    }
    return ev
  })
  if (!changed) return prev
  const stillWaiting = events.some((ev) => ev.type === 'permission_request' && !ev.resolved)
  return {
    ...prev,
    events,
    status: stillWaiting ? 'waiting' : prev.status === 'waiting' ? 'busy' : prev.status,
    statusDetail: stillWaiting ? prev.statusDetail : '',
  }
}

// ---- External store ----------------------------------------------------------------------------

const sessions = new Map<string, ChatSessionState>()
const listeners = new Set<() => void>()

function notify() {
  for (const l of listeners) l()
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener)
  return () => listeners.delete(listener)
}

function updateSession(key: string, updater: (prev: ChatSessionState) => ChatSessionState): void {
  const prev = sessions.get(key) ?? createEmptyChatState()
  const next = updater(prev)
  if (next === prev && sessions.has(key)) return
  sessions.set(key, next)
  notify()
}

export function getChatSession(key: string): ChatSessionState {
  return sessions.get(key) ?? EMPTY_STATE
}

export function useChatSession(key: string): ChatSessionState {
  return useSyncExternalStore(subscribe, () => sessions.get(key) ?? EMPTY_STATE)
}

export function patchChatSession(key: string, patch: Partial<ChatSessionState>): void {
  updateSession(key, (prev) => ({ ...prev, ...patch }))
}

export function commitHistory(key: string, resp: ChatHistoryResponse): void {
  updateSession(key, (prev) => applyHistory(prev, resp))
}

export function commitOlderHistory(key: string, resp: ChatHistoryResponse): void {
  updateSession(key, (prev) => prependOlderHistory(prev, resp))
}

export function commitDelta(
  key: string,
  resp: Pick<ChatDeltaResponse, 'events'> & Partial<ChatDeltaResponse>,
): void {
  updateSession(key, (prev) => applyDeltaEvents(prev, resp))
}

export function commitPermissionResolved(key: string, requestId: string, decision: string): void {
  updateSession(key, (prev) => markPermissionResolved(prev, requestId, decision))
}

export function setDraft(key: string, draft: string): void {
  updateSession(key, (prev) => (prev.draft === draft ? prev : { ...prev, draft }))
}

export function setScrollState(
  key: string,
  scrollTop: number | null,
  pinnedBottom: boolean,
): void {
  updateSession(key, (prev) =>
    prev.scrollTop === scrollTop && prev.pinnedBottom === pinnedBottom
      ? prev
      : { ...prev, scrollTop, pinnedBottom },
  )
}

export function setScrollTop(key: string, scrollTop: number | null): void {
  updateSession(key, (prev) => (prev.scrollTop === scrollTop ? prev : { ...prev, scrollTop }))
}

export function setPendingText(key: string, pendingText: string | null): void {
  updateSession(key, (prev) =>
    prev.pendingText === pendingText ? prev : { ...prev, pendingText },
  )
}

export function clearSession(key: string): void {
  if (sessions.delete(key)) notify()
}
