import { apiGet } from '@/lib/api'
import type { InteractionMode, PermissionDecision, RuntimeMode } from '@/lib/contracts.generated'
import { dispatchCommand, setRuntimePrefix } from '@/lib/runtime/client-runtime'
import { kws } from '@/lib/term/kws'
import type {
  ChatActionResponse,
  ChatAttachmentPayload,
  ChatDeltaResponse,
  ChatEvent,
  ChatHistoryResponse,
  ChatModelsResponse,
  QueuedMessageItem,
  SessionRuntime,
  SubagentHistoryResponse,
} from './events'

export function setChatPrefix(prefix?: string): void {
  if (prefix) setRuntimePrefix(prefix)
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

export interface SendChatMessageOpts {
  pane?: string
  attachments?: ChatAttachmentPayload[]
  model?: string
  effort?: string
  runtime_mode?: RuntimeMode | string
  interaction_mode?: InteractionMode | string
  service_tier?: string
  commandId?: string
}

export async function sendChatMessage(
  nodeIp: string,
  name: string,
  text: string,
  paneOrOpts?: string | SendChatMessageOpts,
): Promise<ChatActionResponse> {
  const opts: SendChatMessageOpts =
    typeof paneOrOpts === 'string' ? { pane: paneOrOpts } : paneOrOpts || {}
  const payload: Record<string, unknown> = { text }
  if (opts.pane) payload.pane = opts.pane
  if (opts.attachments && opts.attachments.length > 0) payload.attachments = opts.attachments
  if (opts.model) payload.model = opts.model
  if (opts.effort) payload.effort = opts.effort
  if (opts.runtime_mode) payload.runtime_mode = opts.runtime_mode
  if (opts.interaction_mode) payload.interaction_mode = opts.interaction_mode
  if (opts.service_tier) payload.service_tier = opts.service_tier
  return dispatchCommand<ChatActionResponse>('chat.send', nodeIp, name, payload, {
    commandId: opts.commandId,
  })
}

export async function cancelChatTurn(
  nodeIp: string,
  name: string,
  opts: { force?: boolean; commandId?: string } = {},
): Promise<ChatActionResponse> {
  const payload: Record<string, unknown> = {}
  if (opts.force) payload.force = true
  return dispatchCommand<ChatActionResponse>('chat.cancel', nodeIp, name, payload, {
    commandId: opts.commandId,
  })
}

export async function respondChatPermission(
  nodeIp: string,
  name: string,
  requestId: string,
  decision: PermissionDecision | string,
  optionId?: string,
  feedback?: string,
  answers?: Record<string, unknown>,
  opts: { pane?: string; interrupt?: boolean; commandId?: string } = {},
): Promise<ChatActionResponse> {
  const payload: Record<string, unknown> = {
    request_id: requestId,
    decision,
  }
  if (optionId) payload.option_id = optionId
  if (feedback && feedback.trim()) payload.feedback = feedback.trim()
  if (answers && Object.keys(answers).length > 0) payload.answers = answers
  if (opts.pane) payload.pane = opts.pane
  if (typeof opts.interrupt === 'boolean') payload.interrupt = opts.interrupt
  return dispatchCommand<ChatActionResponse>('chat.permission', nodeIp, name, payload, {
    commandId: opts.commandId,
  })
}

export async function handoffSession(
  nodeIp: string,
  name: string,
  targetRuntime: SessionRuntime,
  mode: 'resume' | 'fork' | 'takeover' | string,
  newName?: string,
  opts: { commandId?: string } = {},
): Promise<ChatActionResponse> {
  const payload: Record<string, unknown> = {
    target_runtime: targetRuntime,
    mode,
  }
  if (newName) payload.new_name = newName
  return dispatchCommand<ChatActionResponse>('chat.handoff', nodeIp, name, payload, {
    commandId: opts.commandId,
  })
}

export async function setChatMode(
  nodeIp: string,
  name: string,
  opts: {
    runtime_mode?: RuntimeMode | string
    interaction_mode?: InteractionMode | string
    commandId?: string
  },
): Promise<ChatActionResponse> {
  const payload: Record<string, unknown> = {}
  if (opts.runtime_mode) payload.runtime_mode = opts.runtime_mode
  if (opts.interaction_mode) payload.interaction_mode = opts.interaction_mode
  return dispatchCommand<ChatActionResponse>('chat.set_mode', nodeIp, name, payload, {
    commandId: opts.commandId,
  })
}

export async function setChatModel(
  nodeIp: string,
  name: string,
  opts: {
    model?: string
    effort?: string
    service_tier?: string
    commandId?: string
  },
): Promise<ChatActionResponse> {
  const payload: Record<string, unknown> = {}
  if (opts.model) payload.model = opts.model
  if (opts.effort) payload.effort = opts.effort
  if (opts.service_tier) payload.service_tier = opts.service_tier
  return dispatchCommand<ChatActionResponse>('chat.set_model', nodeIp, name, payload, {
    commandId: opts.commandId,
  })
}

export async function compactChatSession(
  nodeIp: string,
  name: string,
  instructions?: string,
  opts: { commandId?: string } = {},
): Promise<ChatActionResponse> {
  const payload: Record<string, unknown> = {}
  if (instructions && instructions.trim()) payload.instructions = instructions.trim()
  return dispatchCommand<ChatActionResponse>('chat.compact', nodeIp, name, payload, {
    commandId: opts.commandId,
  })
}

export async function steerChatTurn(
  nodeIp: string,
  name: string,
  text: string,
  interrupt = false,
  pane?: string,
  opts: { commandId?: string } = {},
): Promise<ChatActionResponse> {
  const payload: Record<string, unknown> = {
    text,
    interrupt,
  }
  if (pane) payload.pane = pane
  return dispatchCommand<ChatActionResponse>('chat.steer', nodeIp, name, payload, {
    commandId: opts.commandId,
  })
}

export async function fetchChatModels(
  nodeIp: string,
  name: string,
): Promise<ChatModelsResponse> {
  const qs = new URLSearchParams()
  qs.set('node_ip', nodeIp)
  qs.set('ip', nodeIp)
  qs.set('name', name)
  return apiGet<ChatModelsResponse>('/api/kore/chat/models?' + qs.toString())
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
  opts: { pane?: string; mode?: 'queue' | 'steer'; commandId?: string } = {},
): Promise<ChatQueueResponse> {
  return dispatchCommand<ChatQueueResponse>(
    'queue.enqueue',
    nodeIp,
    name,
    {
      text,
      ...(opts.pane ? { pane: opts.pane } : {}),
      ...(opts.mode ? { mode: opts.mode } : {}),
    },
    { commandId: opts.commandId },
  )
}

export async function updateQueuedChatMessage(
  nodeIp: string,
  name: string,
  itemId: string,
  text: string,
  opts: { commandId?: string } = {},
): Promise<ChatQueueResponse> {
  return dispatchCommand<ChatQueueResponse>(
    'queue.update',
    nodeIp,
    name,
    {
      item_id: itemId,
      text,
    },
    { commandId: opts.commandId },
  )
}

export async function deleteQueuedChatMessage(
  nodeIp: string,
  name: string,
  itemId: string,
  opts: { commandId?: string } = {},
): Promise<ChatQueueResponse> {
  return dispatchCommand<ChatQueueResponse>(
    'queue.delete',
    nodeIp,
    name,
    {
      item_id: itemId,
    },
    { commandId: opts.commandId },
  )
}

export async function moveQueuedChatMessage(
  nodeIp: string,
  name: string,
  itemId: string,
  direction: 'up' | 'down',
  opts: { commandId?: string } = {},
): Promise<ChatQueueResponse> {
  return dispatchCommand<ChatQueueResponse>(
    'queue.move',
    nodeIp,
    name,
    {
      item_id: itemId,
      direction,
    },
    { commandId: opts.commandId },
  )
}

export async function clearQueuedChatMessages(
  nodeIp: string,
  name: string,
  opts: { commandId?: string } = {},
): Promise<ChatQueueResponse> {
  return dispatchCommand<ChatQueueResponse>('queue.clear', nodeIp, name, {}, {
    commandId: opts.commandId,
  })
}

export async function steerChatNow(
  nodeIp: string,
  name: string,
  opts: { itemId?: string; text?: string; pane?: string; interrupt?: boolean; commandId?: string },
): Promise<ChatQueueResponse> {
  return dispatchCommand<ChatQueueResponse>(
    'queue.steer_now',
    nodeIp,
    name,
    {
      ...(opts.itemId ? { item_id: opts.itemId } : {}),
      ...(opts.text !== undefined ? { text: opts.text } : {}),
      ...(opts.pane ? { pane: opts.pane } : {}),
      ...(opts.interrupt ? { interrupt: true } : {}),
    },
    { commandId: opts.commandId },
  )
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
          typeof resp.runtime_mode === 'string' ||
          typeof resp.interaction_mode === 'string' ||
          typeof resp.model === 'string' ||
          typeof resp.effort === 'string' ||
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
