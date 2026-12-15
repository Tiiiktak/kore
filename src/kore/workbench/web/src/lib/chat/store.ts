import { useSyncExternalStore } from 'react'
import type { InteractionMode, RuntimeMode } from '@/lib/contracts.generated'
import type {
  BackgroundTaskEvent,
  ChatAwayInfo,
  ChatDeltaResponse,
  ChatEvent,
  ChatHistoryResponse,
  ChatPromptScreen,
  ChatSpinnerInfo,
  PermissionRequestEvent,
  PlanReviewEvent,
  QuestionEvent,
  QueuedMessageItem,
  SubagentSummary,
  SubagentUpdateEvent,
  TaskListEvent,
  ToolResultEvent,
} from './events'

export interface EnrichedSubagentSummary extends SubagentSummary {
  parent_agent_id?: string
  current_tool?: string
  tool_uses?: number
}

export interface ChatUsageSummary {
  inputTokens: number
  outputTokens: number
  cacheReadTokens: number
  cacheWriteTokens: number
  latestContextTokens: number
  contextWindow: number
  latestContextPct: number | null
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
  bindingSource: string
  bindingVerified: boolean | null
  paneId: string
  sessionTitle: string
  subagents: EnrichedSubagentSummary[]
  latestTaskList: TaskListEvent | null
  activeBackgroundTasks: BackgroundTaskEvent[]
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
  runtimeMode: RuntimeMode | ''
  interactionMode: InteractionMode
  model: string
  effort: string
  serviceTier: string
  availableModes: string[]
  away: ChatAwayInfo | null
  // Server-backed durable projection + follow-up queue
  storeSeq: number
  queue: QueuedMessageItem[]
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
  latestContextTokens: 0,
  contextWindow: 0,
  latestContextPct: null,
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
  bindingSource: '',
  bindingVerified: null,
  paneId: '',
  sessionTitle: '',
  subagents: [],
  latestTaskList: null,
  activeBackgroundTasks: [],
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
  runtimeMode: '',
  interactionMode: 'default',
  model: '',
  effort: '',
  serviceTier: '',
  availableModes: [],
  away: null,
  storeSeq: 0,
  queue: [],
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
    subagents: [],
    activeBackgroundTasks: [],
    availableModes: [],
    queue: [],
    usage: { ...EMPTY_USAGE },
  }
}

export function normalizeRuntimeMode(raw?: string | null): RuntimeMode | '' {
  const low = (raw || '').trim().toLowerCase().replace(/_/g, '-')
  if (!low || low === 'plan') return ''
  if (low === 'approval-required' || low === 'default' || low === 'suggest' || low === 'ask') {
    return 'approval-required'
  }
  if (low === 'auto-accept-edits' || low === 'acceptedits' || low === 'auto-edit') {
    return 'auto-accept-edits'
  }
  if (low === 'auto') {
    return 'auto'
  }
  if (
    low === 'full-access' ||
    low === 'bypasspermissions' ||
    low === 'bypass' ||
    low === 'yolo' ||
    low === 'full-auto' ||
    low === 'never'
  ) {
    return 'full-access'
  }
  return ''
}

export function normalizeInteractionMode(
  interaction?: string | null,
  permissionMode?: string | null,
): InteractionMode | '' {
  const low = (interaction || '').trim().toLowerCase()
  if (low === 'plan') return 'plan'
  if (low === 'default') return 'default'
  if ((permissionMode || '').trim().toLowerCase() === 'plan') return 'plan'
  return ''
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

    // Newer permission_request with same request_id updates resolved/decision/feedback in place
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
          feedback: ev.feedback ?? old.feedback,
          subject: ev.subject ?? old.subject,
          plan_path: ev.plan_path ?? old.plan_path,
          plan_text: ev.plan_text ?? old.plan_text,
          response_capability: ev.response_capability ?? old.response_capability,
        }
        continue
      }
      out.push(ev)
      continue
    }

    // Deduplicate/update plan_review events by request_id or tool_id when approval updates arrive
    if (ev.type === 'plan_review' && (ev.request_id || ev.tool_id)) {
      const idx = out.findIndex((item) => {
        if (item.type !== 'plan_review') return false
        if (ev.request_id && item.request_id === ev.request_id) return true
        if (ev.tool_id && item.tool_id === ev.tool_id) return true
        return false
      })
      if (idx >= 0) {
        const old = out[idx] as PlanReviewEvent
        out[idx] = {
          ...old,
          ...ev,
          id: old.id,
          ts: old.ts || ev.ts,
          request_id: ev.request_id || old.request_id,
          tool_id: ev.tool_id || old.tool_id,
          title: ev.title || old.title,
          plan_path: ev.plan_path || old.plan_path,
          plan_text: ev.plan_text || old.plan_text,
          status: ev.status ?? old.status,
          feedback: ev.feedback ?? old.feedback,
          options: ev.options?.length ? ev.options : old.options,
          response_capability: ev.response_capability ?? old.response_capability,
        }
        continue
      }
      out.push(ev)
      continue
    }

    // Coalesce question answered receipts into the original question card in place
    if (ev.type === 'question' && (ev.request_id || ev.tool_id)) {
      const idx = out.findIndex((item) => {
        if (item.type !== 'question') return false
        if (ev.request_id && item.request_id === ev.request_id) return true
        if (ev.tool_id && item.tool_id === ev.tool_id) return true
        return false
      })
      if (idx >= 0) {
        const old = out[idx] as QuestionEvent
        out[idx] = {
          ...old,
          ...ev,
          request_id: ev.request_id || old.request_id,
          tool_id: ev.tool_id || old.tool_id,
          questions: ev.questions?.length ? ev.questions : old.questions,
          answered: ev.answered ?? old.answered,
          answer_text: ev.answer_text ?? old.answer_text,
          response_capability: ev.response_capability ?? old.response_capability,
        }
        continue
      }
      out.push(ev)
      continue
    }

    // Coalesce background_task lifecycle updates (start -> completion) into one durable row
    if (ev.type === 'background_task') {
      const idx = out.findIndex((item) => {
        if (item.type !== 'background_task') return false
        if (ev.task_id && item.task_id === ev.task_id) return true
        if (ev.tool_id && (item.tool_id === ev.tool_id || item.task_id === ev.tool_id)) return true
        return false
      })
      if (idx >= 0) {
        const old = out[idx] as BackgroundTaskEvent
        out[idx] = {
          ...old,
          ...ev,
          id: old.id,
          ts: old.ts || ev.ts,
          task_id: ev.task_id || old.task_id,
          tool_id: ev.tool_id || old.tool_id,
          kind: ev.kind || old.kind,
          label: ev.label || old.label,
          command: ev.command || old.command,
          output: ev.output || old.output,
          output_file: ev.output_file || old.output_file,
          summary: ev.summary || old.summary,
        }
        continue
      }
      out.push(ev)
      continue
    }

    // Coalesce subagent_update lifecycle updates (spawn -> agent_id bind -> completion) in place
    if (ev.type === 'subagent_update') {
      const idx = out.findIndex((item) => {
        if (item.type !== 'subagent_update') return false
        if (ev.agent_id && item.agent_id === ev.agent_id) return true
        if (ev.tool_id && (item.tool_id === ev.tool_id || item.agent_id === ev.tool_id)) return true
        return false
      })
      if (idx >= 0) {
        const old = out[idx] as SubagentUpdateEvent
        const nextState = ev.state || old.state
        const isTerminal =
          nextState === 'completed' || nextState === 'failed' || nextState === 'stopped'
        out[idx] = {
          ...old,
          ...ev,
          id: old.id,
          ts: old.ts || ev.ts,
          agent_id: ev.agent_id || old.agent_id,
          parent_agent_id: ev.parent_agent_id || old.parent_agent_id,
          tool_id: ev.tool_id || old.tool_id,
          label: ev.label || old.label,
          agent_type: ev.agent_type || old.agent_type,
          model: ev.model || old.model,
          state: nextState,
          description: ev.description || old.description,
          summary: ev.summary || old.summary,
          result: ev.result || old.result,
          tokens: ev.tokens ?? old.tokens,
          tool_uses: ev.tool_uses ?? old.tool_uses,
          duration_ms: ev.duration_ms ?? old.duration_ms,
          current_tool: isTerminal ? undefined : (ev.current_tool ?? old.current_tool),
          has_transcript: ev.has_transcript ?? old.has_transcript,
          color: ev.color || old.color,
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

function mergeSubagentRoster(
  serverRoster: SubagentSummary[] | undefined,
  prevRoster: EnrichedSubagentSummary[],
  events: ChatEvent[],
): EnrichedSubagentSummary[] {
  const byId = new Map<string, EnrichedSubagentSummary>()
  const base = Array.isArray(serverRoster) ? serverRoster : prevRoster
  for (const item of base) {
    if (item && item.agent_id) {
      const prev = prevRoster.find((p) => p.agent_id === item.agent_id)
      const ext = item as EnrichedSubagentSummary
      byId.set(item.agent_id, {
        ...prev,
        ...ext,
        parent_agent_id: ext.parent_agent_id || prev?.parent_agent_id,
        current_tool:
          item.state === 'completed' || item.state === 'failed' || item.state === 'stopped'
            ? undefined
            : (ext.current_tool ?? prev?.current_tool),
        tool_uses: ext.tool_uses ?? prev?.tool_uses,
      })
    }
  }
  for (const ev of events) {
    if (ev.type !== 'subagent_update' || !ev.agent_id) continue
    const prev = byId.get(ev.agent_id)
    const nextState = ev.state || prev?.state || 'idle'
    const isTerminal =
      nextState === 'completed' || nextState === 'failed' || nextState === 'stopped'
    byId.set(ev.agent_id, {
      agent_id: ev.agent_id,
      parent_agent_id: ev.parent_agent_id || prev?.parent_agent_id,
      name: prev?.name || ev.label,
      label: ev.label || prev?.label || ev.agent_id,
      agent_type: ev.agent_type || prev?.agent_type,
      description: ev.description || prev?.description,
      model: ev.model || prev?.model,
      color: ev.color || prev?.color,
      team_name: prev?.team_name,
      state: nextState,
      has_transcript: Boolean(ev.has_transcript || prev?.has_transcript),
      updated_at: Math.max(ev.ts || 0, prev?.updated_at || 0) || undefined,
      summary: ev.summary || prev?.summary,
      tokens: ev.tokens ?? prev?.tokens,
      tool_uses: ev.tool_uses ?? prev?.tool_uses,
      current_tool: isTerminal ? undefined : (ev.current_tool ?? prev?.current_tool),
    })
  }
  return Array.from(byId.values()).sort((a, b) => {
    const aw = a.state === 'working' ? 1 : 0
    const bw = b.state === 'working' ? 1 : 0
    if (aw !== bw) return bw - aw
    return (b.updated_at || 0) - (a.updated_at || 0)
  })
}

function sameSubagents(a: EnrichedSubagentSummary[], b: EnrichedSubagentSummary[]): boolean {
  if (a === b) return true
  if (a.length !== b.length) return false
  for (let i = 0; i < a.length; i++) {
    if (
      a[i].agent_id !== b[i].agent_id ||
      a[i].state !== b[i].state ||
      a[i].label !== b[i].label ||
      a[i].has_transcript !== b[i].has_transcript ||
      (a[i].current_tool || '') !== (b[i].current_tool || '') ||
      (a[i].tool_uses || 0) !== (b[i].tool_uses || 0) ||
      (a[i].parent_agent_id || '') !== (b[i].parent_agent_id || '') ||
      (a[i].summary || '') !== (b[i].summary || '') ||
      (a[i].tokens || 0) !== (b[i].tokens || 0) ||
      (a[i].updated_at || 0) !== (b[i].updated_at || 0)
    ) {
      return false
    }
  }
  return true
}

function inferContextWindow(model?: string, provider?: string): number {
  const m = (model || '').toLowerCase()
  const p = (provider || '').toLowerCase()
  if (m.includes('gemini') || (!m && p === 'agy')) return 1_000_000
  if (m.includes('gpt-5') || m.includes('gpt-6') || m.includes('codex')) return 400_000
  if (m.includes('claude')) return 200_000
  return p === 'agy' ? 1_000_000 : 200_000
}

function deriveMetadata(events: ChatEvent[], fallbackStatus: string, fallbackDetail: string) {
  const toolResults: Record<string, ToolResultEvent> = {}
  let inputTokens = 0
  let outputTokens = 0
  let cacheReadTokens = 0
  let cacheWriteTokens = 0
  let latestContextTokens = 0
  let contextWindow = 0
  let latestContextPct: number | null = null
  let costUsd = 0
  let hasCost = false
  let model: string | undefined
  let status = fallbackStatus
  let statusDetail = fallbackDetail
  let runtimeMode: RuntimeMode | '' = ''
  let interactionMode: InteractionMode | '' = ''
  let permissionMode = ''
  let effort = ''
  let serviceTier = ''
  let availableModes: string[] | null = null
  let lastSeq = 0
  let latestTaskList: TaskListEvent | null = null
  const bgMap = new Map<string, BackgroundTaskEvent>()

  for (const ev of events) {
    if (typeof ev.seq === 'number' && ev.seq > lastSeq) lastSeq = ev.seq

    if (ev.type === 'tool_result' && ev.tool_id) {
      toolResults[ev.tool_id] = ev
    } else if (ev.type === 'usage') {
      const evIn = ev.input_tokens || 0
      const evOut = ev.output_tokens || 0
      const evCr = ev.cache_read_tokens || 0
      const evCw = (ev.cache_write_tokens ?? ev.cache_creation_tokens) || 0
      inputTokens += evIn
      outputTokens += evOut
      cacheReadTokens += evCr
      cacheWriteTokens += evCw
      if (ev.model) model = ev.model
      // Track latest single-turn context occupancy (not cumulative across turns!)
      const turnCtx =
        typeof ev.context_tokens === 'number' && ev.context_tokens > 0
          ? ev.context_tokens
          : evIn + evCr + evCw
      if (turnCtx > 0) {
        latestContextTokens = turnCtx
        const win =
          typeof ev.context_window === 'number' && ev.context_window > 0
            ? ev.context_window
            : inferContextWindow(ev.model || model, ev.provider)
        contextWindow = win
        latestContextPct =
          typeof ev.context_pct === 'number' && Number.isFinite(ev.context_pct)
            ? Math.max(0, Math.min(100, Math.round(ev.context_pct)))
            : Math.max(0, Math.min(100, Math.round((turnCtx / win) * 100)))
      } else if (typeof ev.context_pct === 'number' && Number.isFinite(ev.context_pct)) {
        latestContextPct = Math.max(0, Math.min(100, Math.round(ev.context_pct)))
      }
      if (typeof ev.cost_usd === 'number' && Number.isFinite(ev.cost_usd)) {
        costUsd += ev.cost_usd
        hasCost = true
      }
    } else if (ev.type === 'assistant_message' && ev.model) {
      model = ev.model
    } else if (ev.type === 'status') {
      status = ev.state || status
      statusDetail = ev.detail || ''
      if (ev.model) model = ev.model
      if (ev.effort) effort = ev.effort
      if (ev.service_tier) serviceTier = ev.service_tier
      if (ev.permission_mode) permissionMode = ev.permission_mode
      const rm = normalizeRuntimeMode(ev.runtime_mode || ev.permission_mode)
      if (rm) runtimeMode = rm
      const im = normalizeInteractionMode(ev.interaction_mode, ev.permission_mode)
      if (im) interactionMode = im
      if (typeof ev.context_pct === 'number' && Number.isFinite(ev.context_pct)) {
        latestContextPct = Math.max(0, Math.min(100, Math.round(ev.context_pct)))
      }
      if (Array.isArray(ev.available_modes) && ev.available_modes.length > 0) {
        availableModes = ev.available_modes
      }
    } else if (ev.type === 'task_list') {
      latestTaskList = ev
    } else if (ev.type === 'background_task') {
      bgMap.set(ev.task_id || ev.id, ev)
    } else if (ev.type === 'permission_request') {
      if (!ev.resolved) {
        status = 'waiting'
        statusDetail = ev.tool_name ? `等待授权: ${ev.tool_name}` : '等待授权'
      }
    } else if (ev.type === 'plan_review') {
      if (ev.status === 'pending') {
        status = 'waiting'
        statusDetail = ev.title ? `等待审批计划: ${ev.title}` : '等待审批计划'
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

  const activeBackgroundTasks = Array.from(bgMap.values()).filter((t) => t.state === 'working')

  return {
    toolResults,
    usage: {
      inputTokens,
      outputTokens,
      cacheReadTokens,
      cacheWriteTokens,
      latestContextTokens,
      contextWindow,
      latestContextPct,
      costUsd,
      hasCost,
      model,
    },
    status,
    statusDetail,
    runtimeMode,
    interactionMode,
    permissionMode,
    model: model || '',
    effort,
    serviceTier,
    availableModes,
    lastSeq,
    latestTaskList,
    activeBackgroundTasks,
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

export interface DeltaBindingTransition {
  becameUnbound: boolean
  rebound: boolean
}

export function classifyDeltaBindingChange(
  prev: ChatSessionState,
  resp: Partial<ChatDeltaResponse>,
): DeltaBindingTransition {
  const hadConversation =
    prev.transcriptBound === true ||
    prev.events.length > 0 ||
    prev.endOffset > 0 ||
    prev.inode > 0 ||
    Boolean(prev.providerSessionId) ||
    prev.subagents.length > 0

  if (resp.transcript_bound === false) {
    return { becameUnbound: hadConversation, rebound: false }
  }

  const inodeChanged =
    prev.inode > 0 &&
    typeof resp.inode === 'number' &&
    resp.inode > 0 &&
    resp.inode !== prev.inode
  const sidChanged = Boolean(
    prev.providerSessionId &&
      typeof resp.provider_session_id === 'string' &&
      resp.provider_session_id &&
      resp.provider_session_id !== prev.providerSessionId,
  )
  const providerChanged = Boolean(
    prev.provider &&
      typeof resp.provider === 'string' &&
      resp.provider &&
      resp.provider !== prev.provider &&
      prev.provider !== 'shell' &&
      resp.provider !== 'shell',
  )
  const rebound = Boolean(resp.compacted || inodeChanged || sidChanged || providerChanged)
  return { becameUnbound: false, rebound }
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

  const isDifferentBinding =
    !bound ||
    (prev.inode > 0 && typeof resp.inode === 'number' && resp.inode !== prev.inode) ||
    Boolean(
      prev.providerSessionId &&
        resp.provider_session_id !== undefined &&
        resp.provider_session_id !== prev.providerSessionId,
    ) ||
    Boolean(prev.provider && resp.provider && resp.provider !== prev.provider)

  const pendingText = isDifferentBinding
    ? null
    : matchesPendingUserMessage(events, prev.pendingText)
      ? null
      : prev.pendingText

  const spinner = resp.spinner !== undefined ? resp.spinner : null
  const terminalDraft = typeof resp.terminal_draft === 'string' ? resp.terminal_draft : ''
  const promptScreen = resp.prompt_screen !== undefined ? resp.prompt_screen : null
  const contextPct =
    resp.context_pct !== undefined ? resp.context_pct : meta.usage.latestContextPct
  const permissionMode =
    typeof resp.permission_mode === 'string' && resp.permission_mode
      ? resp.permission_mode
      : meta.permissionMode
  const runtimeMode =
    normalizeRuntimeMode(resp.runtime_mode) ||
    meta.runtimeMode ||
    normalizeRuntimeMode(permissionMode)
  const interactionMode: InteractionMode =
    normalizeInteractionMode(resp.interaction_mode, resp.permission_mode) ||
    meta.interactionMode ||
    (isDifferentBinding ? 'default' : prev.interactionMode)
  const model = resp.model || meta.model || (isDifferentBinding ? '' : prev.model)
  const effort = resp.effort || meta.effort || (isDifferentBinding ? '' : prev.effort)
  const serviceTier =
    resp.service_tier || meta.serviceTier || (isDifferentBinding ? '' : prev.serviceTier)
  const availableModes = Array.isArray(resp.available_modes)
    ? resp.available_modes
    : meta.availableModes ?? (isDifferentBinding ? [] : prev.availableModes)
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

  const subagents = bound
    ? mergeSubagentRoster(resp.subagents, isDifferentBinding ? [] : prev.subagents, events)
    : []

  return {
    ...prev,
    events,
    toolResults: meta.toolResults,
    usage: meta.usage,
    status,
    statusDetail,
    lastSeq: isDifferentBinding ? meta.lastSeq : Math.max(prev.lastSeq, meta.lastSeq),
    initialized: resp.ok === false ? prev.initialized : true,
    loading: false,
    loadingMore: false,
    error: resp.ok === false ? resp.error || '加载对话失败' : null,
    transcriptBound: bound,
    provider: resp.provider ?? prev.provider,
    runtime: resp.runtime ?? prev.runtime,
    providerSessionId:
      resp.provider_session_id !== undefined
        ? resp.provider_session_id
        : isDifferentBinding
          ? ''
          : prev.providerSessionId,
    bindingSource: resp.binding_source ?? prev.bindingSource,
    bindingVerified:
      typeof resp.binding_verified === 'boolean' ? resp.binding_verified : prev.bindingVerified,
    paneId: resp.pane_id ?? prev.paneId,
    sessionTitle:
      resp.session_title !== undefined
        ? resp.session_title
        : isDifferentBinding
          ? ''
          : prev.sessionTitle,
    subagents,
    latestTaskList: meta.latestTaskList,
    activeBackgroundTasks: meta.activeBackgroundTasks,
    hasMore: !!resp.has_more,
    nextBeforeOffset: resp.next_before_offset ?? null,
    endOffset: typeof resp.end_offset === 'number' ? resp.end_offset : isDifferentBinding ? 0 : prev.endOffset,
    inode: typeof resp.inode === 'number' ? resp.inode : isDifferentBinding ? 0 : prev.inode,
    spinner,
    terminalDraft,
    promptScreen,
    contextPct,
    permissionMode,
    runtimeMode,
    interactionMode,
    model,
    effort,
    serviceTier,
    availableModes,
    away,
    storeSeq: typeof resp.store_seq === 'number' ? resp.store_seq : prev.storeSeq,
    queue: Array.isArray(resp.queue) ? resp.queue : prev.queue,
    scrollTop: isDifferentBinding ? null : prev.scrollTop,
    pinnedBottom: isDifferentBinding ? true : prev.pinnedBottom,
    pendingText,
  }
}

export function prependOlderHistory(
  prev: ChatSessionState,
  resp: ChatHistoryResponse,
): ChatSessionState {
  const events = normalizeAndMergeEvents(prev.events, resp.events || [], 'prepend')
  const meta = deriveMetadata(events, prev.status, prev.statusDetail)
  const subagents = mergeSubagentRoster(undefined, prev.subagents, events)
  return {
    ...prev,
    events,
    toolResults: meta.toolResults,
    usage: meta.usage,
    subagents,
    latestTaskList: meta.latestTaskList ?? prev.latestTaskList,
    activeBackgroundTasks: meta.activeBackgroundTasks,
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
  const { becameUnbound, rebound } = classifyDeltaBindingChange(prev, resp)

  // When the underlying terminal agent exits or switches to an unbound fresh session,
  // immediately clear all cached events & telemetry from the closed conversation so
  // stale messages from the previous agent never ghost on screen.
  if (becameUnbound) {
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
            : 'idle'
    const statusDetail = typeof resp.status_detail === 'string' ? resp.status_detail : ''
    return {
      ...prev,
      events: [],
      toolResults: {},
      usage: { ...EMPTY_USAGE },
      status,
      statusDetail,
      lastSeq: 0,
      initialized: resp.ok === false ? prev.initialized : true,
      loading: false,
      loadingMore: false,
      error: null,
      transcriptBound: false,
      provider: resp.provider ?? prev.provider,
      runtime: resp.runtime ?? prev.runtime,
      providerSessionId: resp.provider_session_id ?? '',
      bindingSource: resp.binding_source ?? prev.bindingSource,
      bindingVerified:
        typeof resp.binding_verified === 'boolean' ? resp.binding_verified : prev.bindingVerified,
      paneId: resp.pane_id ?? prev.paneId,
      sessionTitle: resp.session_title ?? '',
      subagents: [],
      latestTaskList: null,
      activeBackgroundTasks: [],
      hasMore: false,
      nextBeforeOffset: null,
      endOffset: 0,
      inode: 0,
      spinner,
      terminalDraft,
      promptScreen,
      contextPct,
      permissionMode,
      runtimeMode: normalizeRuntimeMode(resp.runtime_mode) || normalizeRuntimeMode(permissionMode),
      interactionMode:
        normalizeInteractionMode(resp.interaction_mode, resp.permission_mode) || 'default',
      model: resp.model || '',
      effort: resp.effort || '',
      serviceTier: resp.service_tier || '',
      availableModes: Array.isArray(resp.available_modes) ? resp.available_modes : [],
      away,
      scrollTop: null,
      pinnedBottom: true,
      pendingText: null,
    }
  }

  // Monotonic cursor guard: on the same file inode without rebind/compaction, ignore any
  // stale/out-of-order delta frame whose byte offset regresses behind our already-loaded tail.
  const isRegressiveFrame =
    !rebound &&
    prev.inode > 0 &&
    typeof resp.inode === 'number' &&
    resp.inode === prev.inode &&
    typeof resp.offset === 'number' &&
    resp.offset < prev.endOffset
  const incoming = isRegressiveFrame ? [] : resp.events || []
  const baseEvents = rebound ? [] : prev.events
  const events =
    incoming.length > 0 || rebound
      ? normalizeAndMergeEvents(baseEvents, incoming, 'append')
      : prev.events
  const meta =
    events === prev.events && !rebound
      ? {
          toolResults: prev.toolResults,
          usage: prev.usage,
          status: prev.status,
          statusDetail: prev.statusDetail,
          runtimeMode: prev.runtimeMode,
          interactionMode: prev.interactionMode as InteractionMode | '',
          permissionMode: prev.permissionMode,
          model: prev.model,
          effort: prev.effort,
          serviceTier: prev.serviceTier,
          availableModes: prev.availableModes as string[] | null,
          lastSeq: prev.lastSeq,
          latestTaskList: prev.latestTaskList,
          activeBackgroundTasks: prev.activeBackgroundTasks,
        }
      : deriveMetadata(events, rebound ? 'idle' : prev.status, rebound ? '' : prev.statusDetail)

  const bound =
    typeof resp.transcript_bound === 'boolean'
      ? resp.transcript_bound
      : prev.transcriptBound === true || events.length > 0 || (resp.offset ?? 0) > 0
        ? true
        : prev.transcriptBound

  const pendingText = rebound
    ? null
    : matchesPendingUserMessage(events, prev.pendingText)
      ? null
      : prev.pendingText

  const spinner = resp.spinner !== undefined ? resp.spinner : rebound ? null : prev.spinner
  const terminalDraft =
    typeof resp.terminal_draft === 'string'
      ? resp.terminal_draft
      : rebound
        ? ''
        : prev.terminalDraft
  const promptScreen =
    resp.prompt_screen !== undefined ? resp.prompt_screen : rebound ? null : prev.promptScreen
  const contextPct =
    resp.context_pct !== undefined
      ? resp.context_pct
      : meta.usage.latestContextPct !== null
        ? meta.usage.latestContextPct
        : rebound
          ? null
          : prev.contextPct
  const permissionMode =
    typeof resp.permission_mode === 'string' && resp.permission_mode
      ? resp.permission_mode
      : meta.permissionMode || (rebound ? '' : prev.permissionMode)
  const runtimeMode =
    normalizeRuntimeMode(resp.runtime_mode) ||
    meta.runtimeMode ||
    normalizeRuntimeMode(resp.permission_mode) ||
    (rebound ? '' : prev.runtimeMode)
  const interactionMode: InteractionMode =
    normalizeInteractionMode(resp.interaction_mode, resp.permission_mode) ||
    meta.interactionMode ||
    (rebound ? 'default' : prev.interactionMode)
  const model = resp.model || meta.model || (rebound ? '' : prev.model)
  const effort = resp.effort || meta.effort || (rebound ? '' : prev.effort)
  const serviceTier = resp.service_tier || meta.serviceTier || (rebound ? '' : prev.serviceTier)
  const availableModes = Array.isArray(resp.available_modes)
    ? resp.available_modes
    : meta.availableModes ?? (rebound ? [] : prev.availableModes)
  const away = resp.away !== undefined ? resp.away : rebound ? null : prev.away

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
  const providerSessionId =
    resp.provider_session_id !== undefined
      ? resp.provider_session_id
      : rebound
        ? ''
        : prev.providerSessionId
  const bindingSource = resp.binding_source ?? prev.bindingSource
  const bindingVerified =
    typeof resp.binding_verified === 'boolean' ? resp.binding_verified : prev.bindingVerified
  const paneId = resp.pane_id ?? prev.paneId
  const sessionTitle =
    resp.session_title !== undefined
      ? resp.session_title
      : rebound
        ? ''
        : prev.sessionTitle
  const subagents = rebound
    ? mergeSubagentRoster(resp.subagents, [], events)
    : events !== prev.events || Array.isArray(resp.subagents)
      ? mergeSubagentRoster(resp.subagents, prev.subagents, events)
      : prev.subagents
  const endOffset = isRegressiveFrame
    ? prev.endOffset
    : typeof resp.offset === 'number'
      ? resp.offset
      : rebound
        ? 0
        : prev.endOffset
  const inode = typeof resp.inode === 'number' ? resp.inode : rebound ? 0 : prev.inode
  const lastSeq = rebound ? meta.lastSeq : Math.max(prev.lastSeq, meta.lastSeq)
  const storeSeq = typeof resp.store_seq === 'number' ? resp.store_seq : prev.storeSeq
  const nextQueue = Array.isArray(resp.queue) ? resp.queue : prev.queue
  const sameQueue =
    nextQueue === prev.queue ||
    (nextQueue.length === prev.queue.length &&
      nextQueue.every(
        (q, i) =>
          q.id === prev.queue[i]?.id &&
          q.text === prev.queue[i]?.text &&
          q.status === prev.queue[i]?.status &&
          q.position === prev.queue[i]?.position,
      ))
  const hasMore = rebound ? false : prev.hasMore
  const nextBeforeOffset = rebound ? null : prev.nextBeforeOffset
  const scrollTop = rebound ? null : prev.scrollTop
  const pinnedBottom = rebound ? true : prev.pinnedBottom

  if (
    !rebound &&
    events === prev.events &&
    status === prev.status &&
    statusDetail === prev.statusDetail &&
    lastSeq === prev.lastSeq &&
    storeSeq === prev.storeSeq &&
    sameQueue &&
    initialized === prev.initialized &&
    bound === prev.transcriptBound &&
    provider === prev.provider &&
    runtime === prev.runtime &&
    providerSessionId === prev.providerSessionId &&
    bindingSource === prev.bindingSource &&
    bindingVerified === prev.bindingVerified &&
    paneId === prev.paneId &&
    sessionTitle === prev.sessionTitle &&
    sameSubagents(subagents, prev.subagents) &&
    endOffset === prev.endOffset &&
    inode === prev.inode &&
    pendingText === prev.pendingText &&
    terminalDraft === prev.terminalDraft &&
    contextPct === prev.contextPct &&
    permissionMode === prev.permissionMode &&
    runtimeMode === prev.runtimeMode &&
    interactionMode === prev.interactionMode &&
    model === prev.model &&
    effort === prev.effort &&
    serviceTier === prev.serviceTier &&
    availableModes.length === prev.availableModes.length &&
    availableModes.every((m, i) => m === prev.availableModes[i]) &&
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
    bindingSource,
    bindingVerified,
    paneId,
    sessionTitle,
    subagents,
    latestTaskList: meta.latestTaskList,
    activeBackgroundTasks: meta.activeBackgroundTasks,
    hasMore,
    nextBeforeOffset,
    endOffset,
    inode,
    spinner,
    terminalDraft,
    promptScreen,
    contextPct,
    permissionMode,
    runtimeMode,
    interactionMode,
    model,
    effort,
    serviceTier,
    availableModes,
    away,
    storeSeq,
    queue: sameQueue ? prev.queue : nextQueue,
    scrollTop,
    pinnedBottom,
    pendingText,
  }
}

export function markPermissionResolved(
  prev: ChatSessionState,
  requestId: string,
  decision: string,
  feedback?: string,
): ChatSessionState {
  let changed = false
  const lowerDecision = decision.toLowerCase()
  const isDeny =
    lowerDecision.includes('deny') ||
    lowerDecision.includes('decline') ||
    lowerDecision.includes('reject') ||
    lowerDecision.includes('cancel')
  const events = prev.events.map((ev) => {
    if (ev.type === 'permission_request' && ev.request_id === requestId) {
      changed = true
      return {
        ...ev,
        resolved: true,
        decision,
        feedback: feedback ?? ev.feedback,
      }
    }
    if (ev.type === 'plan_review' && ev.request_id === requestId) {
      changed = true
      return {
        ...ev,
        status: isDeny ? 'rejected' : 'approved',
        feedback: feedback ?? ev.feedback,
      }
    }
    if (ev.type === 'question' && ev.request_id === requestId) {
      changed = true
      return {
        ...ev,
        answered: true,
        answer_text: feedback ?? ev.answer_text,
      }
    }
    return ev
  })
  if (!changed) return prev
  const stillWaiting = events.some(
    (ev) =>
      (ev.type === 'permission_request' && !ev.resolved) ||
      (ev.type === 'plan_review' && ev.status === 'pending') ||
      (ev.type === 'question' && !ev.answered && Boolean(ev.request_id)),
  )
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

export function commitPermissionResolved(
  key: string,
  requestId: string,
  decision: string,
  feedback?: string,
): void {
  updateSession(key, (prev) => markPermissionResolved(prev, requestId, decision, feedback))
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
