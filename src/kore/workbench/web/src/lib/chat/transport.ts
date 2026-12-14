import { apiGet, TOKEN } from '@/lib/api'
import { withBase } from '@/lib/base'
import { kws } from '@/lib/term/kws'
import type {
  ChatActionResponse,
  ChatDeltaResponse,
  ChatEvent,
  ChatHistoryResponse,
  QueuedMessageItem,
  SessionRuntime,
  SubagentHistoryResponse,
} from './events'

let chatPrefix = 'kore-'

export function setChatPrefix(prefix?: string): void {
  if (prefix) chatPrefix = prefix
}

function fullName(name: string): string {
  return chatPrefix && name.startsWith(chatPrefix) ? name : chatPrefix + name
}

function authHeaders(): Record<string, string> {
  return TOKEN ? { Authorization: 'Bearer ' + TOKEN } : {}
}

async function chatPost<T = ChatActionResponse>(
  path: string,
  confirmVerb: string,
  body: { node_ip: string; name: string } & Record<string, unknown>,
): Promise<T> {
  const confirm = `${confirmVerb}:${body.node_ip}:${fullName(body.name)}`
  const res = await fetch(withBase(path), {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', ...authHeaders() },
    body: JSON.stringify({ ...body, confirm }),
  })
  const data = (await res.json().catch(() => ({ error: 'HTTP ' + res.status }))) as Record<
    string,
    unknown
  >
  if (!res.ok) {
    const msg =
      (typeof data.refused === 'string' && data.refused) ||
      (typeof data.error === 'string' && data.error) ||
      'HTTP ' + res.status
    throw new Error(msg)
  }
  return data as T
}

export async function fetchChatHistory(
  nodeIp: string,
  name: string,
  opts: { limit?: number; before_offset?: number; pane?: string } = {},
): Promise<ChatHistoryResponse> {
  const qs = new URLSearchParams()
  qs.set('node_ip', nodeIp)
  qs.set('name', name)
  if (typeof opts.limit === 'number') qs.set('limit', String(opts.limit))
  if (typeof opts.before_offset === 'number') qs.set('before_offset', String(opts.before_offset))
  if (opts.pane) qs.set('pane', opts.pane)
  return apiGet<ChatHistoryResponse>('/api/kore/chat/history?' + qs.toString())
}

export async function fetchChatDelta(
  nodeIp: string,
  name: string,
  opts: { offset: number; inode: number; after_seq?: number; pane?: string },
): Promise<ChatDeltaResponse> {
  const qs = new URLSearchParams()
  qs.set('node_ip', nodeIp)
  qs.set('name', name)
  qs.set('offset', String(opts.offset))
  qs.set('inode', String(opts.inode))
  if (typeof opts.after_seq === 'number') qs.set('after_seq', String(opts.after_seq))
  if (opts.pane) qs.set('pane', opts.pane)
  return apiGet<ChatDeltaResponse>('/api/kore/chat/delta?' + qs.toString())
}

export async function fetchSubagentHistory(
  nodeIp: string,
  name: string,
  agentId: string,
  opts: { limit?: number; before_offset?: number; pane?: string } = {},
): Promise<SubagentHistoryResponse> {
  const qs = new URLSearchParams()
  qs.set('node_ip', nodeIp)
  qs.set('name', name)
  qs.set('agent_id', agentId)
  if (typeof opts.limit === 'number') qs.set('limit', String(opts.limit))
  if (typeof opts.before_offset === 'number') qs.set('before_offset', String(opts.before_offset))
  if (opts.pane) qs.set('pane', opts.pane)
  return apiGet<SubagentHistoryResponse>('/api/kore/chat/subagent?' + qs.toString())
}

export async function sendChatMessage(
  nodeIp: string,
  name: string,
  text: string,
  pane?: string,
): Promise<ChatActionResponse> {
  const body: { node_ip: string; name: string; text: string; pane?: string } = {
    node_ip: nodeIp,
    name,
    text,
  }
  if (pane) body.pane = pane
  return chatPost<ChatActionResponse>('/api/kore/chat/send', 'chat-send', body)
}

export async function cancelChatTurn(nodeIp: string, name: string): Promise<ChatActionResponse> {
  return chatPost<ChatActionResponse>('/api/kore/chat/cancel', 'chat-cancel', {
    node_ip: nodeIp,
    name,
  })
}

export async function respondChatPermission(
  nodeIp: string,
  name: string,
  requestId: string,
  decision: string,
  optionId?: string,
  feedback?: string,
): Promise<ChatActionResponse> {
  const body: {
    node_ip: string
    name: string
    request_id: string
    decision: string
    option_id?: string
    feedback?: string
  } = {
    node_ip: nodeIp,
    name,
    request_id: requestId,
    decision,
  }
  if (optionId) body.option_id = optionId
  if (feedback && feedback.trim()) body.feedback = feedback.trim()
  return chatPost<ChatActionResponse>('/api/kore/chat/permission', 'chat-permission', body)
}

export async function handoffSession(
  nodeIp: string,
  name: string,
  targetRuntime: SessionRuntime,
  mode: 'resume' | 'fork' | 'takeover' | string,
  newName?: string,
): Promise<ChatActionResponse> {
  const body: {
    node_ip: string
    name: string
    target_runtime: SessionRuntime
    mode: string
    new_name?: string
  } = {
    node_ip: nodeIp,
    name,
    target_runtime: targetRuntime,
    mode,
  }
  if (newName) body.new_name = newName
  return chatPost<ChatActionResponse>('/api/kore/chat/handoff', 'chat-handoff', body)
}

export interface ChatQueueResponse {
  ok: boolean
  item?: QueuedMessageItem
  items?: QueuedMessageItem[]
  removed?: number
  error?: string
}

export async function fetchChatQueue(nodeIp: string, name: string): Promise<QueuedMessageItem[]> {
  const qs = new URLSearchParams({ node_ip: nodeIp, name })
  const res = await apiGet<ChatQueueResponse>('/api/kore/chat/queue?' + qs.toString())
  return Array.isArray(res.items) ? res.items : []
}

export async function enqueueChatMessage(
  nodeIp: string,
  name: string,
  text: string,
  opts: { pane?: string; mode?: 'queue' | 'steer' } = {},
): Promise<ChatQueueResponse> {
  return chatPost<ChatQueueResponse>('/api/kore/chat/queue', 'chat-queue', {
    node_ip: nodeIp,
    name,
    op: 'enqueue',
    text,
    ...(opts.pane ? { pane: opts.pane } : {}),
    ...(opts.mode ? { mode: opts.mode } : {}),
  })
}

export async function updateQueuedChatMessage(
  nodeIp: string,
  name: string,
  itemId: string,
  text: string,
): Promise<ChatQueueResponse> {
  return chatPost<ChatQueueResponse>('/api/kore/chat/queue', 'chat-queue', {
    node_ip: nodeIp,
    name,
    op: 'update',
    item_id: itemId,
    text,
  })
}

export async function deleteQueuedChatMessage(
  nodeIp: string,
  name: string,
  itemId: string,
): Promise<ChatQueueResponse> {
  return chatPost<ChatQueueResponse>('/api/kore/chat/queue', 'chat-queue', {
    node_ip: nodeIp,
    name,
    op: 'delete',
    item_id: itemId,
  })
}

export async function moveQueuedChatMessage(
  nodeIp: string,
  name: string,
  itemId: string,
  direction: 'up' | 'down',
): Promise<ChatQueueResponse> {
  return chatPost<ChatQueueResponse>('/api/kore/chat/queue', 'chat-queue', {
    node_ip: nodeIp,
    name,
    op: 'move',
    item_id: itemId,
    direction,
  })
}

export async function clearQueuedChatMessages(
  nodeIp: string,
  name: string,
): Promise<ChatQueueResponse> {
  return chatPost<ChatQueueResponse>('/api/kore/chat/queue', 'chat-queue', {
    node_ip: nodeIp,
    name,
    op: 'clear',
  })
}

export async function steerChatNow(
  nodeIp: string,
  name: string,
  opts: { itemId?: string; text?: string; pane?: string; interrupt?: boolean },
): Promise<ChatQueueResponse> {
  return chatPost<ChatQueueResponse>('/api/kore/chat/queue', 'chat-queue', {
    node_ip: nodeIp,
    name,
    op: 'steer_now',
    ...(opts.itemId ? { item_id: opts.itemId } : {}),
    ...(opts.text !== undefined ? { text: opts.text } : {}),
    ...(opts.pane ? { pane: opts.pane } : {}),
    ...(opts.interrupt ? { interrupt: true } : {}),
  })
}

// ---- Real-time subscription (WS chat_sub with adaptive HTTP delta polling fallback) ------------

export interface ChatSubscribeParams {
  nodeIp: string
  name: string
  pane?: string
  getCursor: () => { offset: number; inode: number; afterSeq: number; busy: boolean }
  onError?: (err: Error) => void
}

export type ChatDeltaCallback = (
  delta: Pick<ChatDeltaResponse, 'events'> & Partial<ChatDeltaResponse>,
) => void

interface KwsChatHandlers {
  chat_event?: (msg: { event?: ChatEvent; events?: ChatEvent[]; offset?: number; inode?: number }) => void
  chat_delta?: (msg: Partial<ChatDeltaResponse> & { events?: ChatEvent[] }) => void
  chat_err?: (msg: { error?: string }) => void
  chat_end?: () => void
  _up?: () => void
  _down?: () => void
  pane?: string
  offset?: number
  inode?: number
  after_seq?: number
  getCursor?: () => { offset: number; inode: number; after_seq: number }
}

interface KwsWithChat {
  subChat?: (id: string, nodeIp: string, name: string, handlers: KwsChatHandlers) => void
  unsubChat?: (id: string) => void
  connected: () => boolean
}

const POLL_BUSY_MS = 1200
const POLL_IDLE_MS = 3000

export function subscribeChat(
  key: string,
  params: ChatSubscribeParams,
  onDelta: ChatDeltaCallback,
): () => void {
  let stopped = false
  let timer: ReturnType<typeof setTimeout> | null = null
  let inFlight = false
  let wsActive = false

  const kwsExt = kws as unknown as KwsWithChat
  const subId = `chat:${key}:${Date.now().toString(36)}`

  const clearTimer = () => {
    if (timer !== null) {
      clearTimeout(timer)
      timer = null
    }
  }

  const schedulePoll = (delay?: number) => {
    if (stopped || wsActive) return
    clearTimer()
    const { busy } = params.getCursor()
    const ms = delay ?? (busy ? POLL_BUSY_MS : POLL_IDLE_MS)
    timer = setTimeout(runPoll, ms)
  }

  const runPoll = async () => {
    if (stopped || wsActive || inFlight) return
    inFlight = true
    try {
      const cursor = params.getCursor()
      const resp = await fetchChatDelta(params.nodeIp, params.name, {
        offset: cursor.offset,
        inode: cursor.inode,
        after_seq: cursor.afterSeq,
        pane: params.pane,
      })
      if (stopped) return
      if (resp.ok) {
        if (
          (resp.events && resp.events.length > 0) ||
          resp.compacted ||
          resp.offset !== cursor.offset ||
          resp.inode !== cursor.inode ||
          typeof resp.transcript_bound === 'boolean' ||
          typeof resp.status === 'string' ||
          resp.spinner !== undefined ||
          typeof resp.terminal_draft === 'string' ||
          resp.prompt_screen !== undefined ||
          resp.context_pct !== undefined ||
          typeof resp.permission_mode === 'string' ||
          resp.away !== undefined ||
          typeof resp.binding_source === 'string' ||
          Array.isArray(resp.subagents)
        ) {
          onDelta(resp)
        }
      }
    } catch (err) {
      if (!stopped && params.onError) {
        params.onError(err instanceof Error ? err : new Error(String(err)))
      }
    } finally {
      inFlight = false
      if (!stopped && !wsActive) schedulePoll()
    }
  }

  if (typeof kwsExt.subChat === 'function') {
    wsActive = kwsExt.connected()
    const initCursor = params.getCursor()
    kwsExt.subChat(subId, params.nodeIp, params.name, {
      pane: params.pane,
      offset: initCursor.offset,
      inode: initCursor.inode,
      after_seq: initCursor.afterSeq,
      getCursor: () => {
        const c = params.getCursor()
        return { offset: c.offset, inode: c.inode, after_seq: c.afterSeq }
      },
      chat_event: (msg) => {
        if (stopped) return
        const events = msg.events ?? (msg.event ? [msg.event] : [])
        if (events.length > 0) {
          onDelta({
            events,
            offset: msg.offset,
            inode: msg.inode,
          })
        }
      },
      chat_delta: (msg) => {
        if (stopped) return
        onDelta({
          ...msg,
          events: msg.events ?? [],
        })
      },
      chat_err: (msg) => {
        if (stopped) return
        wsActive = false
        if (msg.error && params.onError) params.onError(new Error(msg.error))
        schedulePoll(POLL_BUSY_MS)
      },
      chat_end: () => {
        if (stopped) return
        wsActive = false
        schedulePoll(POLL_IDLE_MS)
      },
      _up: () => {
        if (stopped) return
        wsActive = true
        clearTimer()
      },
      _down: () => {
        if (stopped) return
        wsActive = false
        schedulePoll(POLL_BUSY_MS)
      },
    })
    if (!wsActive) schedulePoll(POLL_BUSY_MS)
  } else {
    schedulePoll(POLL_BUSY_MS)
  }

  return () => {
    stopped = true
    clearTimer()
    if (typeof kwsExt.unsubChat === 'function') {
      kwsExt.unsubChat(subId)
    }
  }
}
