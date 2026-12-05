import { useSyncExternalStore } from 'react'
import type {
  ChatDeltaResponse,
  ChatEvent,
  ChatHistoryResponse,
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
  // Preserved across Chat <-> Terminal view switches
  draft: string
  scrollTop: number | null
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
  draft: '',
  scrollTop: null,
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
  for (let i = events.length - 1; i >= Math.max(0, events.length - 10); i--) {
    const ev = events[i]
    if (ev.type === 'user_message' && ev.text.trim() === trimmed) return true
  }
  return false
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

  return {
    ...prev,
    events,
    toolResults: meta.toolResults,
    usage: meta.usage,
    status: meta.status,
    statusDetail: meta.statusDetail,
    lastSeq: Math.max(prev.lastSeq, meta.lastSeq),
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

  return {
    ...prev,
    events,
    toolResults: meta.toolResults,
    usage: meta.usage,
    status: meta.status,
    statusDetail: meta.statusDetail,
    lastSeq: Math.max(prev.lastSeq, meta.lastSeq),
    transcriptBound: bound,
    provider: resp.provider ?? prev.provider,
    runtime: resp.runtime ?? prev.runtime,
    providerSessionId: resp.provider_session_id ?? prev.providerSessionId,
    endOffset: typeof resp.offset === 'number' ? resp.offset : prev.endOffset,
    inode: typeof resp.inode === 'number' ? resp.inode : prev.inode,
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
