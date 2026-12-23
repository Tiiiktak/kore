// Unified Kore Client Runtime — single control-plane connection & domain projection store.
//
// Responsibilities:
//  1. Subscribes once to `/ws` control frames (`hello`, `roster_snapshot`, `roster_update`,
//     `projection_update`, `queue_update`, `command_receipt`, `capabilities`) with monotonic
//     `brokerSeq` replay across reconnects.
//  2. Automatically degrades to adaptive REST polling ONLY when WS is unavailable, eliminating
//     redundant per-tab polling while WS push is healthy.
//  3. Publishes capability manifests so UI components render strictly from capabilities
//     rather than hardcoding provider names.
//  4. Syncs live `queue_update` pushes straight into the chat session store.
//  5. Provides idempotent `dispatchCommand()` targeting `POST /api/v2/command`.

import { useSyncExternalStore } from 'react'
import {
  apiGet,
  kActivityList,
  kTunnelsList,
  kUndoCloseList,
  safeHttpUrl,
  setKorePrefix,
  TOKEN,
  type ActivityRecord,
  type LayoutSyncPayload,
  type TunnelRecord,
  type UiPromptFrame,
  type UndoableEntry,
} from '@/lib/api'
import { activityStore } from '@/lib/activity'
import { withBase } from '@/lib/base'
import {
  PROTOCOL_VERSION,
  type CapabilitiesManifest,
  type CommandReceipt,
  type CommandType,
  type ControlServerFrame,
  type ProviderCapabilities,
  type RuntimeMode,
  type ServerLayoutTree,
  type ServerSplitNode,
  type SessionProjection,
} from '@/lib/contracts.generated'
import { kws } from '@/lib/term/kws'
import type { Roster } from '@/lib/types'

const ALL_RUNTIME_MODES: RuntimeMode[] = [
  'approval-required',
  'auto-accept-edits',
  'auto',
  'full-access',
]

const FALLBACK_PROVIDERS: Record<string, ProviderCapabilities> = {
  claude: {
    id: 'claude',
    label: 'Claude',
    aliases: ['claude-code', 'claude_code'],
    supports_structured: false,
    supports_tmux: false,
    supports_native_pty: true,
    supports_handoff: false,
    supports_fork: false,
    supports_cancel: true,
    supports_permissions: true,
    supports_subagents: true,
    supports_plan_mode: true,
    supports_acp: false,
    supports_active_steering: false,
    supports_feedback: true,
    supports_compact: true,
    supports_model_switch: true,
    supports_effort: true,
    supports_attachments: true,
    supports_questions: true,
    default_runtime: 'native-pty',
    default_view: 'terminal',
    slash_commands: [
      { cmd: '/compact', desc: '压缩当前对话上下文', instant: true },
      { cmd: '/clear', desc: '清空对话上下文', instant: true },
      { cmd: '/status', desc: '查看会话与模型状态', instant: true },
      { cmd: '/model', desc: '查看或切换当前模型', instant: false },
      { cmd: '/cost', desc: '查看 Token 与费用消耗', instant: true },
      { cmd: '/plan', desc: '进入规划模式', instant: false },
      { cmd: '/help', desc: '查看可用斜杠命令', instant: true },
    ],
    permission_modes: ['default', 'acceptEdits', 'plan', 'bypassPermissions'],
    supported_runtime_modes: [...ALL_RUNTIME_MODES],
    reasoning_efforts: ['low', 'medium', 'high', 'max'],
    service_tiers: [],
    default_models: ['claude-sonnet-4-6', 'claude-opus-4-6', 'claude-haiku-4-5'],
  },
  codex: {
    id: 'codex',
    label: 'Codex',
    aliases: ['openai-codex', 'ducx', 'ducxmax', 'ducx-max'],
    supports_structured: false,
    supports_tmux: false,
    supports_native_pty: true,
    supports_handoff: false,
    supports_fork: false,
    supports_cancel: true,
    supports_permissions: true,
    supports_subagents: true,
    supports_plan_mode: true,
    supports_acp: false,
    supports_active_steering: true,
    supports_feedback: true,
    supports_compact: true,
    supports_model_switch: true,
    supports_effort: true,
    supports_attachments: true,
    supports_questions: true,
    default_runtime: 'native-pty',
    default_view: 'terminal',
    slash_commands: [
      { cmd: '/model', desc: '切换模型或思考深度', instant: false },
      { cmd: '/compact', desc: '压缩当前对话上下文', instant: true },
      { cmd: '/status', desc: '查看会话、模型与配额状态', instant: true },
      { cmd: '/diff', desc: '查看当前工作区 Git 改动', instant: true },
      { cmd: '/approvals', desc: '查看或调整审批策略', instant: false },
      { cmd: '/new', desc: '开启新对话轮次', instant: true },
      { cmd: '/help', desc: '查看可用斜杠命令', instant: true },
    ],
    permission_modes: ['suggest', 'auto-edit', 'full-auto'],
    supported_runtime_modes: [...ALL_RUNTIME_MODES],
    reasoning_efforts: ['minimal', 'low', 'medium', 'high', 'xhigh'],
    service_tiers: ['fast', 'flex'],
    default_models: ['gpt-5.4', 'gpt-5.3-codex', 'o4-mini'],
  },
  agy: {
    id: 'agy',
    label: 'Antigravity',
    aliases: ['antigravity', 'antigravity-cli'],
    supports_structured: false,
    supports_tmux: false,
    supports_native_pty: true,
    supports_handoff: false,
    supports_fork: false,
    supports_cancel: true,
    supports_permissions: true,
    supports_subagents: true,
    supports_plan_mode: true,
    supports_acp: true,
    supports_active_steering: false,
    supports_feedback: true,
    supports_compact: true,
    supports_model_switch: true,
    supports_effort: false,
    supports_attachments: true,
    supports_questions: true,
    default_runtime: 'native-pty',
    default_view: 'terminal',
    slash_commands: [
      { cmd: '/plan', desc: '先制定详细步骤方案再执行', instant: false },
      { cmd: '/compact', desc: '压缩当前对话上下文', instant: true },
      { cmd: '/goal', desc: '开启持久目标模式直到完全达成', instant: false },
      { cmd: '/grill-me', desc: '通过交互式追问对齐设计决策', instant: false },
      { cmd: '/boost', desc: '深度思考、多视角与严格校验', instant: false },
      { cmd: '/swarm', desc: '拉起多 Agent 协作群组', instant: false },
      { cmd: '/learn', desc: '沉淀本次经验到持久化记忆', instant: true },
      { cmd: '/schedule', desc: '设置定时任务或单次提醒', instant: false },
    ],
    permission_modes: ['default', 'acceptEdits', 'plan', 'yolo'],
    supported_runtime_modes: [...ALL_RUNTIME_MODES],
    reasoning_efforts: [],
    service_tiers: [],
    default_models: [],
  },
  acp: {
    id: 'acp',
    label: 'ACP Agent',
    aliases: ['opencode', 'kiro', 'pi', 'muse', 'aider'],
    supports_structured: false,
    supports_tmux: false,
    supports_native_pty: true,
    supports_handoff: false,
    supports_fork: false,
    supports_cancel: true,
    supports_permissions: true,
    supports_subagents: true,
    supports_plan_mode: true,
    supports_acp: true,
    supports_active_steering: false,
    supports_feedback: true,
    supports_compact: true,
    supports_model_switch: true,
    supports_effort: false,
    supports_attachments: true,
    supports_questions: true,
    default_runtime: 'native-pty',
    default_view: 'terminal',
    slash_commands: [
      { cmd: '/status', desc: '查看会话状态', instant: true },
      { cmd: '/compact', desc: '压缩当前对话上下文', instant: true },
      { cmd: '/help', desc: '查看可用斜杠命令', instant: true },
    ],
    permission_modes: ['default', 'auto', 'full-access'],
    supported_runtime_modes: [...ALL_RUNTIME_MODES],
    reasoning_efforts: [],
    service_tiers: [],
    default_models: [],
  },
  shell: {
    id: 'shell',
    label: 'Shell',
    aliases: ['bash', 'zsh', 'sh', 'terminal'],
    supports_structured: false,
    supports_tmux: false,
    supports_native_pty: true,
    supports_handoff: false,
    supports_fork: false,
    supports_cancel: true,
    supports_permissions: false,
    supports_subagents: false,
    supports_plan_mode: false,
    supports_acp: false,
    supports_active_steering: false,
    supports_feedback: false,
    supports_compact: false,
    supports_model_switch: false,
    supports_effort: false,
    supports_attachments: false,
    supports_questions: false,
    default_runtime: 'native-pty',
    default_view: 'terminal',
    slash_commands: [],
    permission_modes: [],
    supported_runtime_modes: [],
    reasoning_efforts: [],
    service_tiers: [],
    default_models: [],
  },
}

const UNKNOWN_PROVIDER_DEFAULTS: Omit<ProviderCapabilities, 'id' | 'label'> = {
  aliases: [],
  supports_structured: false,
  supports_tmux: false,
  supports_native_pty: true,
  supports_handoff: false,
  supports_fork: false,
  supports_cancel: true,
  supports_permissions: false,
  supports_subagents: false,
  supports_plan_mode: false,
  supports_acp: false,
  supports_active_steering: false,
  supports_feedback: false,
  supports_compact: false,
  supports_model_switch: false,
  supports_effort: false,
  supports_attachments: false,
  supports_questions: false,
  default_runtime: 'native-pty',
  default_view: 'terminal',
  slash_commands: [],
  permission_modes: [],
  supported_runtime_modes: [],
  reasoning_efforts: [],
  service_tiers: [],
  default_models: [],
}

function normalizeProviderCapabilities(
  raw: Partial<ProviderCapabilities> | undefined,
  fallback?: ProviderCapabilities,
): ProviderCapabilities {
  const base: ProviderCapabilities = fallback || {
    id: raw?.id || 'unknown',
    label: raw?.label || raw?.id || 'Agent',
    ...UNKNOWN_PROVIDER_DEFAULTS,
  }
  if (!raw) return base
  return {
    ...base,
    ...raw,
    aliases: Array.isArray(raw.aliases) ? raw.aliases : base.aliases,
    slash_commands: Array.isArray(raw.slash_commands) ? raw.slash_commands : base.slash_commands,
    permission_modes: Array.isArray(raw.permission_modes)
      ? raw.permission_modes
      : base.permission_modes,
    supported_runtime_modes: Array.isArray(raw.supported_runtime_modes)
      ? raw.supported_runtime_modes
      : base.supported_runtime_modes,
    reasoning_efforts: Array.isArray(raw.reasoning_efforts)
      ? raw.reasoning_efforts
      : base.reasoning_efforts,
    service_tiers: Array.isArray(raw.service_tiers) ? raw.service_tiers : base.service_tiers,
    default_models: Array.isArray(raw.default_models) ? raw.default_models : base.default_models,
  }
}

function mergeProviders(
  incoming?: Record<string, ProviderCapabilities> | Array<string | Partial<ProviderCapabilities>>,
): Record<string, ProviderCapabilities> {
  const out: Record<string, ProviderCapabilities> = { ...FALLBACK_PROVIDERS }
  if (!incoming) return out
  if (Array.isArray(incoming)) {
    for (const item of incoming) {
      if (typeof item === 'string') {
        const k = item.toLowerCase()
        out[k] = normalizeProviderCapabilities({ id: k, label: item }, FALLBACK_PROVIDERS[k])
      } else if (item && typeof item === 'object' && typeof item.id === 'string') {
        const k = item.id.toLowerCase()
        out[k] = normalizeProviderCapabilities(item, FALLBACK_PROVIDERS[k])
      }
    }
    return out
  }
  for (const [key, raw] of Object.entries(incoming)) {
    const k = key.toLowerCase()
    out[k] = normalizeProviderCapabilities(raw, FALLBACK_PROVIDERS[k])
  }
  return out
}

const DEFAULT_MANIFEST: CapabilitiesManifest = {
  protocol_version: PROTOCOL_VERSION,
  providers: FALLBACK_PROVIDERS,
  profiles: [],
}

export interface OpenUrlNotice {
  url: string
  tunnel_id?: string
  local_port?: number
  node_ip?: string
  session_key?: string
  ts: number
}

export interface ClientRuntimeSnapshot {
  roster: Roster | null
  loading: boolean
  refreshing: boolean
  error: string | null
  fetchedAt: number | null
  connected: boolean
  transport: 'ws' | 'polling'
  protocolVersion: number
  brokerSeq: number
  capabilities: CapabilitiesManifest
  projections: Record<string, SessionProjection>
  recentReceipts: CommandReceipt[]
  undoableEntries: UndoableEntry[]
  uiPrompts: UiPromptFrame[]
  tunnels: TunnelRecord[]
  lastOpenUrl: OpenUrlNotice | null
}

const listeners = new Set<() => void>()
let state: ClientRuntimeSnapshot = {
  roster: null,
  loading: true,
  refreshing: false,
  error: null,
  fetchedAt: null,
  connected: false,
  transport: 'polling',
  protocolVersion: PROTOCOL_VERSION,
  brokerSeq: 0,
  capabilities: DEFAULT_MANIFEST,
  projections: {},
  recentReceipts: [],
  undoableEntries: [],
  uiPrompts: [],
  tunnels: [],
  lastOpenUrl: null,
}

let started = false
let consumerCount = 0
let pollTimer: ReturnType<typeof setInterval> | null = null
let rosterInFlight = false
let prefixCache = 'kore-'

export function getKorePrefix(): string {
  return prefixCache
}

export function setRuntimePrefix(prefix?: string): void {
  if (!prefix) return
  prefixCache = prefix
  setKorePrefix(prefix)
}

export function fullSessionName(name: string): string {
  return prefixCache && name.startsWith(prefixCache) ? name : prefixCache + name
}

function emit() {
  for (const l of listeners) l()
}

function updateState(patch: Partial<ClientRuntimeSnapshot>) {
  state = { ...state, ...patch }
  emit()
}

function applyRoster(r: Roster) {
  if (r.prefix) {
    setRuntimePrefix(r.prefix)
  }
  updateState({
    roster: r,
    loading: false,
    refreshing: false,
    error: r.ok === false ? r.error || '读取失败' : null,
    fetchedAt: Date.now(),
  })
}

async function fetchRosterHttp(force = false): Promise<void> {
  if (rosterInFlight) return
  rosterInFlight = true
  if (force) updateState({ refreshing: true })
  try {
    const r = await apiGet<Roster>(`/api/v2/roster?scan=cluster${force ? '&force=1' : ''}`)
    applyRoster(r)
  } catch (e) {
    updateState({
      loading: false,
      refreshing: false,
      error: (e as Error).message,
    })
  } finally {
    rosterInFlight = false
  }
}

async function fetchCapabilitiesHttp(): Promise<void> {
  try {
    const res = await apiGet<
      { ok: boolean; providers?: Record<string, ProviderCapabilities> | Array<string | Partial<ProviderCapabilities>> } &
        Partial<CapabilitiesManifest>
    >('/api/v2/capabilities')
    if (res && res.providers) {
      updateState({
        capabilities: {
          protocol_version: res.protocol_version ?? PROTOCOL_VERSION,
          providers: mergeProviders(res.providers),
          profiles: Array.isArray(res.profiles) ? res.profiles : state.capabilities.profiles,
        },
      })
    }
  } catch {
    /* keep fallback manifest */
  }
}

function dispatchLayoutSyncEvent(
  payload: LayoutSyncPayload | null | undefined,
  revision: number,
  originClientId?: string,
): void {
  if (!payload || typeof window === 'undefined') return
  window.dispatchEvent(
    new CustomEvent('kore:layout-sync-received', {
      detail: { payload, revision, originClientId },
    }),
  )
}

async function seedRexV3StateHttp(): Promise<void> {
  // Hydrate endpoints supported by Rust kore-daemon v0.8.2 without noisy 404s.
  void kActivityList()
    .then((res) => {
      if (res.ok && Array.isArray(res.records)) {
        activityStore.ingestBulk(res.records, false)
      }
    })
    .catch(() => {})

  void kTunnelsList()
    .then((res) => {
      if (res.ok && Array.isArray(res.tunnels)) {
        updateState({ tunnels: res.tunnels })
      }
    })
    .catch(() => {})
}

let eventRosterRefreshTimer: ReturnType<typeof setTimeout> | null = null
function scheduleEventRosterRefresh(): void {
  if (eventRosterRefreshTimer) return
  eventRosterRefreshTimer = setTimeout(() => {
    eventRosterRefreshTimer = null
    void fetchRosterHttp(false)
  }, 120)
}

function handleControlFrame(rawFrame: ControlServerFrame | Record<string, unknown>) {
  if (!rawFrame || typeof rawFrame !== 'object') return
  const f = rawFrame as Record<string, unknown>
  const frameType = typeof f.t === 'string' ? f.t : ''
  const seqNum = typeof f.seq === 'number' ? f.seq : 0

  switch (frameType) {
    case 'hello': {
      const pv =
        typeof f.proto === 'number'
          ? f.proto
          : typeof f.protocol_version === 'number'
            ? f.protocol_version
            : PROTOCOL_VERSION
      const bseq = typeof f.broker_seq === 'number' ? f.broker_seq : 0
      updateState({
        connected: true,
        transport: 'ws',
        protocolVersion: pv,
        brokerSeq: Math.max(state.brokerSeq, bseq),
      })
      return
    }

    case 'welcome': {
      const pv = typeof f.protocol_version === 'number' ? f.protocol_version : state.protocolVersion
      updateState({
        connected: true,
        transport: 'ws',
        protocolVersion: pv,
      })
      scheduleEventRosterRefresh()
      return
    }

    case 'event': {
      if (seqNum) updateState({ brokerSeq: Math.max(state.brokerSeq, seqNum) })
      const outer =
        f.payload && typeof f.payload === 'object' ? (f.payload as Record<string, unknown>) : null
      const outerType =
        typeof outer?.type === 'string'
          ? outer.type
          : typeof f.event === 'string'
            ? f.event
            : ''
      const inner =
        outer?.payload && typeof outer.payload === 'object'
          ? (outer.payload as Record<string, unknown>)
          : null
      const innerEv =
        inner?.event && typeof inner.event === 'object'
          ? (inner.event as Record<string, unknown>)
          : null
      const innerType = typeof innerEv?.type === 'string' ? innerEv.type : ''
      if (
        outerType === 'session_created' ||
        outerType === 'session_destroyed' ||
        outerType === 'session_moved' ||
        outerType === 'hosts_changed' ||
        outerType === 'block_created' ||
        outerType === 'block_closed' ||
        outerType === 'block_exited' ||
        (outerType === 'session_event' &&
          innerType !== 'client_connected' &&
          innerType !== 'client_disconnected')
      ) {
        scheduleEventRosterRefresh()
      }
      return
    }

    case 'session.bootstrap_ok': {
      const nextPatch: Partial<ClientRuntimeSnapshot> = {
        connected: true,
        transport: 'ws',
        brokerSeq: Math.max(state.brokerSeq, seqNum),
      }
      if (f.capabilities && typeof f.capabilities === 'object') {
        const cap = f.capabilities as CapabilitiesManifest
        if (cap.providers) {
          nextPatch.capabilities = {
            protocol_version: cap.protocol_version ?? PROTOCOL_VERSION,
            providers: mergeProviders(cap.providers),
            profiles: Array.isArray(cap.profiles) ? cap.profiles : state.capabilities.profiles,
          }
        }
      }
      if (Array.isArray(f.activities)) {
        activityStore.ingestBulk(f.activities as ActivityRecord[], false)
      }
      if (Array.isArray(f.undoable)) {
        nextPatch.undoableEntries = f.undoable as UndoableEntry[]
      }
      if (Array.isArray(f.tunnels)) {
        nextPatch.tunnels = f.tunnels as TunnelRecord[]
      }
      if (f.layout && typeof f.layout === 'object') {
        const lay = f.layout as { revision?: number; payload?: LayoutSyncPayload }
        dispatchLayoutSyncEvent(
          lay.payload ?? (f.layout as LayoutSyncPayload),
          lay.revision ?? seqNum ?? 1,
        )
      }
      updateState(nextPatch)
      if (f.roster && typeof f.roster === 'object') {
        applyRoster(f.roster as Roster)
      }
      return
    }

    case 'capabilities': {
      const cf = rawFrame as Extract<ControlServerFrame, { t: 'capabilities' }>
      if (cf.manifest && cf.manifest.providers) {
        updateState({
          brokerSeq: Math.max(state.brokerSeq, cf.seq || 0),
          capabilities: {
            protocol_version: cf.manifest.protocol_version ?? PROTOCOL_VERSION,
            providers: mergeProviders(cf.manifest.providers),
            profiles: Array.isArray(cf.manifest.profiles)
              ? cf.manifest.profiles
              : state.capabilities.profiles,
          },
        })
      }
      return
    }

    case 'roster': {
      const payload = (f.data ?? f.roster) as Roster | undefined
      if (payload && typeof payload === 'object') {
        if (seqNum) state = { ...state, brokerSeq: Math.max(state.brokerSeq, seqNum) }
        applyRoster(payload)
      }
      return
    }

    case 'roster_snapshot':
    case 'roster_update': {
      const rf = rawFrame as Extract<ControlServerFrame, { t: 'roster_snapshot' | 'roster_update' }>
      if (rf.roster) {
        if (rf.seq) state = { ...state, brokerSeq: Math.max(state.brokerSeq, rf.seq) }
        applyRoster(rf.roster)
      }
      return
    }

    case 'projection_update': {
      const pf = rawFrame as Extract<ControlServerFrame, { t: 'projection_update' }>
      if (pf.session_key && pf.projection) {
        updateState({
          brokerSeq: Math.max(state.brokerSeq, pf.seq || 0),
          projections: { ...state.projections, [pf.session_key]: pf.projection },
        })
      }
      return
    }

    case 'command_receipt': {
      const cr = rawFrame as Extract<ControlServerFrame, { t: 'command_receipt' }>
      if (cr.receipt) {
        const next = [
          cr.receipt,
          ...state.recentReceipts.filter((r) => r.command_id !== cr.receipt.command_id),
        ].slice(0, 30)
        updateState({
          brokerSeq: Math.max(state.brokerSeq, cr.seq || 0),
          recentReceipts: next,
        })
      }
      return
    }

    case 'activity':
    case 'activity_update': {
      if (seqNum) updateState({ brokerSeq: Math.max(state.brokerSeq, seqNum) })
      const sk = typeof f.session_key === 'string' ? f.session_key : ''
      const recs = Array.isArray(f.records) ? (f.records as ActivityRecord[]) : []
      if (sk) {
        activityStore.ingestSessionRecords(sk, recs, true)
      } else if (recs.length > 0) {
        activityStore.ingestBulk(recs, true)
      }
      return
    }

    case 'undo_close':
    case 'undo_close_update': {
      const entries = Array.isArray(f.items)
        ? (f.items as UndoableEntry[])
        : Array.isArray(f.entries)
          ? (f.entries as UndoableEntry[])
          : []
      updateState({
        brokerSeq: Math.max(state.brokerSeq, seqNum),
        undoableEntries: entries,
      })
      return
    }

    case 'ui_prompt': {
      const promptId =
        typeof f.prompt_id === 'string' && f.prompt_id
          ? f.prompt_id
          : typeof f.id === 'string' && f.id
            ? f.id
            : ''
      if (!promptId) return
      const rawKind = typeof f.mode === 'string' ? f.mode : typeof f.kind === 'string' ? f.kind : ''
      const mode: UiPromptFrame['mode'] =
        rawKind === 'pick' ? 'pick' : rawKind === 'confirm' || rawKind === 'info' ? 'confirm' : 'input'
      const prompt: UiPromptFrame = {
        prompt_id: promptId,
        mode,
        title: typeof f.title === 'string' ? f.title : '需要确认',
        message: typeof f.message === 'string' ? f.message : undefined,
        placeholder:
          typeof f.placeholder === 'string'
            ? f.placeholder
            : typeof f.message === 'string'
              ? f.message
              : undefined,
        options: Array.isArray(f.options)
          ? (f.options as UiPromptFrame['options'])
          : undefined,
        default_value: typeof f.default_value === 'string' ? f.default_value : undefined,
        timeout_s: typeof f.timeout_s === 'number' ? f.timeout_s : 120,
        session_key: typeof f.session_key === 'string' ? f.session_key : undefined,
        received_at: Date.now(),
      }
      const next = [
        ...state.uiPrompts.filter((p) => p.prompt_id !== promptId),
        prompt,
      ]
      updateState({
        brokerSeq: Math.max(state.brokerSeq, seqNum),
        uiPrompts: next,
      })
      return
    }

    case 'ui_prompt_resolved': {
      const promptId = typeof f.prompt_id === 'string' ? f.prompt_id : ''
      const winner = typeof f.winner_client_id === 'string' ? f.winner_client_id : ''
      if (!promptId) return
      const existed = state.uiPrompts.some((p) => p.prompt_id === promptId)
      updateState({
        brokerSeq: Math.max(state.brokerSeq, seqNum),
        uiPrompts: state.uiPrompts.filter((p) => p.prompt_id !== promptId),
      })
      if (existed && typeof window !== 'undefined') {
        window.dispatchEvent(
          new CustomEvent('kore:ui-prompt-resolved', {
            detail: { promptId, winnerClientId: winner, cancelled: f.cancelled === true },
          }),
        )
      }
      return
    }

    case 'layout_sync': {
      if (seqNum) updateState({ brokerSeq: Math.max(state.brokerSeq, seqNum) })
      const rev = typeof f.revision === 'number' ? f.revision : seqNum
      const origin = typeof f.origin_client_id === 'string' ? f.origin_client_id : undefined
      const payload =
        f.payload && typeof f.payload === 'object' ? (f.payload as LayoutSyncPayload) : null
      dispatchLayoutSyncEvent(payload, rev, origin)
      return
    }

    case 'layout_tree': {
      if (seqNum) updateState({ brokerSeq: Math.max(state.brokerSeq, seqNum) })
      const tree =
        f.tree && typeof f.tree === 'object' ? (f.tree as ServerLayoutTree) : null
      if (!tree) return
      // If any leaf block_id is missing from current roster, kick an immediate refresh
      const leafIds: string[] = []
      const walk = (n: ServerSplitNode | null | undefined) => {
        if (!n) return
        if (n.type === 'leaf' && n.block_id) leafIds.push(n.block_id)
        else if (n.type === 'split') {
          walk(n.a)
          walk(n.b)
        }
      }
      walk(tree.root)
      const knownNames = new Set((state.roster?.sessions || []).map((s) => s.name))
      if (leafIds.some((id) => !knownNames.has(id))) {
        void fetchRosterHttp(false)
      }
      if (typeof window !== 'undefined') {
        window.dispatchEvent(
          new CustomEvent('kore:layout-tree-received', {
            detail: { tree, seq: seqNum },
          }),
        )
      }
      return
    }

    case 'open_url': {
      const url = safeHttpUrl(typeof f.url === 'string' ? f.url : '')
      if (!url) return
      const notice: OpenUrlNotice = {
        url,
        tunnel_id: typeof f.tunnel_id === 'string' ? f.tunnel_id : undefined,
        local_port: typeof f.local_port === 'number' ? f.local_port : undefined,
        node_ip: typeof f.node_ip === 'string' ? f.node_ip : undefined,
        session_key: typeof f.session_key === 'string' ? f.session_key : undefined,
        ts: Date.now(),
      }
      updateState({
        brokerSeq: Math.max(state.brokerSeq, seqNum),
        lastOpenUrl: notice,
      })
      if (typeof window !== 'undefined') {
        window.dispatchEvent(new CustomEvent('kore:open-url', { detail: notice }))
      }
      return
    }

    case 'own_block_update': {
      if (seqNum) updateState({ brokerSeq: Math.max(state.brokerSeq, seqNum) })
      return
    }
  }
}

function startFallbackPoll(pollMs: number) {
  if (pollTimer !== null) return
  pollTimer = setInterval(() => {
    // Only poll via REST when WS control push is down (or as a slow 30s safety net)
    if (!state.connected) {
      void fetchRosterHttp(false)
    }
  }, pollMs)
}

function stopFallbackPoll() {
  if (pollTimer !== null) {
    clearInterval(pollTimer)
    pollTimer = null
  }
}

function ensureStarted(pollMs = 6_000) {
  if (started) return
  started = true
  // Seed immediately via fast HTTP read + subscribe to v2.1 WS event stream
  void fetchRosterHttp(false)
  void seedRexV3StateHttp()
  kws.subControl('client-runtime', {
    getAfterSeq: () => state.brokerSeq,
    onFrame: (m) => handleControlFrame(m as ControlServerFrame | Record<string, unknown>),
    _up: () => {
      updateState({ connected: true, transport: 'ws' })
      scheduleEventRosterRefresh()
    },
    _down: () => {
      updateState({ connected: false, transport: 'polling' })
    },
  })
  startFallbackPoll(pollMs)
}

function stopIfUnused() {
  if (consumerCount > 0 || !started) return
  started = false
  stopFallbackPoll()
  kws.unsubControl('client-runtime')
}

export const clientRuntime = {
  retain(pollMs = 6_000): () => void {
    consumerCount += 1
    ensureStarted(pollMs)
    return () => {
      consumerCount = Math.max(0, consumerCount - 1)
      if (consumerCount === 0) stopIfUnused()
    }
  },
  refresh(force = true): Promise<void> {
    return fetchRosterHttp(force)
  },
  refreshCapabilities(): Promise<void> {
    return fetchCapabilitiesHttp()
  },
  refreshUndoable(): Promise<void> {
    return kUndoCloseList()
      .then((res) => {
        const list = Array.isArray(res.entries)
          ? res.entries
          : Array.isArray(res.items)
            ? res.items
            : null
        if (res.ok && list) {
          updateState({ undoableEntries: list })
        }
      })
      .catch(() => {})
  },
  refreshTunnels(): Promise<void> {
    return kTunnelsList()
      .then((res) => {
        if (res.ok && Array.isArray(res.tunnels)) {
          updateState({ tunnels: res.tunnels })
        }
      })
      .catch(() => {})
  },
  dismissUiPrompt(promptId: string): void {
    updateState({
      uiPrompts: state.uiPrompts.filter((p) => p.prompt_id !== promptId),
    })
  },
  clearLastOpenUrl(): void {
    updateState({ lastOpenUrl: null })
  },
  syncProfiles(profiles: Array<Record<string, unknown>>): void {
    updateState({
      capabilities: {
        ...state.capabilities,
        profiles: [...profiles],
      },
    })
  },
  getSnapshot(): ClientRuntimeSnapshot {
    return state
  },
  subscribe(listener: () => void): () => void {
    listeners.add(listener)
    return () => listeners.delete(listener)
  },
}

export function resolveProviderCapabilities(
  provider?: string | null,
  manifest: CapabilitiesManifest = state.capabilities,
): ProviderCapabilities {
  const key = (provider || '').trim().toLowerCase()
  const map = manifest.providers || FALLBACK_PROVIDERS
  if (key && map[key]) return normalizeProviderCapabilities(map[key], FALLBACK_PROVIDERS[key])
  if (key) {
    for (const [k, cap] of Object.entries(map)) {
      if (cap.aliases?.some((a) => a.toLowerCase() === key)) {
        return normalizeProviderCapabilities(cap, FALLBACK_PROVIDERS[k])
      }
    }
  }
  return {
    id: key || 'unknown',
    label: provider || 'Agent',
    ...UNKNOWN_PROVIDER_DEFAULTS,
  }
}

export function isTerminalOnlyProvider(
  provider?: string | null,
  manifest: CapabilitiesManifest = state.capabilities,
): boolean {
  const caps = resolveProviderCapabilities(provider, manifest)
  return !caps.supports_structured && caps.default_view === 'terminal'
}

export function useClientRuntime(): ClientRuntimeSnapshot {
  return useSyncExternalStore(clientRuntime.subscribe, clientRuntime.getSnapshot)
}

export function useProviderCapabilities(provider?: string | null): ProviderCapabilities {
  const snap = useClientRuntime()
  return resolveProviderCapabilities(provider, snap.capabilities)
}

export function useSessionProjection(nodeIp: string, name: string): SessionProjection | null {
  const snap = useClientRuntime()
  const full = fullSessionName(name)
  const fullKey = `${nodeIp}/${full}`
  const bareKey = `${nodeIp}/${name}`
  return snap.projections[fullKey] ?? snap.projections[bareKey] ?? null
}

export function generateCommandId(): string {
  if (typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function') {
    return `cmd_${crypto.randomUUID()}`
  }
  return `cmd_${Date.now().toString(36)}_${Math.random().toString(36).slice(2, 10)}`
}

function isTransientStatus(status: number): boolean {
  return status === 502 || status === 503 || status === 504 || status === 408
}

export async function dispatchCommand<T = Record<string, unknown>>(
  commandType: CommandType,
  nodeIp: string,
  name: string,
  payload: Record<string, unknown> = {},
  opts: { commandId?: string; sync?: boolean; retry?: boolean } = {},
): Promise<T & { ok: boolean; receipt?: CommandReceipt }> {
  const full = fullSessionName(name)
  const commandId = opts.commandId || generateCommandId()
  const bodyStr = JSON.stringify({
    command_id: commandId,
    command_type: commandType,
    node_ip: nodeIp,
    ip: nodeIp,
    name: full,
    payload,
    sync: opts.sync ?? true,
  })
  const headers: Record<string, string> = {
    'Content-Type': 'application/json',
    ...(TOKEN ? { Authorization: 'Bearer ' + TOKEN } : {}),
  }

  const maxAttempts = opts.retry === false ? 1 : 2
  let lastErr: Error | null = null

  for (let attempt = 0; attempt < maxAttempts; attempt++) {
    try {
      const res = await fetch(withBase('/api/v2/command'), {
        method: 'POST',
        headers,
        body: bodyStr,
      })
      if (!res.ok && isTransientStatus(res.status) && attempt + 1 < maxAttempts) {
        await new Promise((r) => setTimeout(r, 350))
        continue
      }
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
      return data as T & { ok: boolean; receipt?: CommandReceipt }
    } catch (err) {
      const e = err instanceof Error ? err : new Error(String(err))
      lastErr = e
      // Retry once on transient network failures (reusing identical command_id for idempotency)
      const isNetworkErr = err instanceof TypeError
      if (isNetworkErr && attempt + 1 < maxAttempts) {
        await new Promise((r) => setTimeout(r, 350))
        continue
      }
      throw e
    }
  }
  throw lastErr ?? new Error('Command dispatch failed')
}
