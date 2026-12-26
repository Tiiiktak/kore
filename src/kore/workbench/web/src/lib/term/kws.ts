// Native Unified WebSocket v2 Transport matching v2/PROTOCOL_V2.md §2.
//
// Single `/ws` multiplexed endpoint carrying:
// - 12-byte big-endian `!BBHQ` binary frames (`TERM_DATA`, `TERM_VIEWPORT` KORESNP1,
//   `TERM_INPUT`, `TERM_RESIZE`, `TERM_RESUME_ACK`, `TERM_SCROLLBACK`, `TERM_SCROLLBACK_REQ`,
//   `TERM_EVENT`, `PING`)
// - JSON control messages (`hello`, `roster`, `layout_sync`, `undo_close`, `activity`,
//   `ui_prompt`, `open_url`, `term_input_ack`, `geom`, `err`, `focus`, `sub`, `unsub`,
//   `term_pause`, `term_resume`, `own_block`, `resize`, `roster_sub`, `ping`/`pong`)
// - Passive any-frame liveness + visibility-safe heartbeat + mobile wake recovery
import { getToken, safeHttpUrl } from '@/lib/api'
import { BASE } from '@/lib/base'
import {
  buildClientReplyFrame,
  normalizeClientPromptRequest,
  parseV21EventFrame,
  type V21BootstrapPayload,
  type V21ClientPerformPayload,
  type V21ClientPromptRequest,
  type V21ClientReplyFrame,
} from '@/lib/v21-layout-bridge'
import {
  FTYPE_PING,
  FTYPE_TERM_INPUT,
  FTYPE_TERM_RESIZE,
  FTYPE_TERM_SCROLLBACK_REQ,
  encodeJsonPayload,
  encodeUtf8,
  packFrame,
  unpackFrame,
  type DecodedBinaryFrame,
  type TermResizeFrame,
} from './binary-wire'
import { buildControlHelloFrame } from './protocol-state'
import { isMobileTerminalEnv } from './mobile-display'
import { setTelemetryClientId, trackTelemetry } from '@/lib/telemetry'
import {
  HTTP_FALLBACK_BACKOFF_MS,
  HTTP_OPEN_TIMEOUT_MS,
  HTTP_SEND_FLUSH_MS,
  HTTP_SEND_IMMEDIATE_BYTES,
  HTTP_SEND_IMMEDIATE_FRAMES,
  b64DecodeToArrayBuffer,
  encodeHttpBinaryFrame,
  encodeHttpTextFrame,
  httpAuthHeaders,
  httpCloseReason,
  httpFrameByteSize,
  httpTransportUrl,
  readPreferHttpFlag,
  takeHttpOutboundBatch,
  writePreferHttpFlag,
  type HttpOutboundFrame,
  type HttpPollFrame,
  type StorageLike,
} from './http-transport'

export const PROTOCOL_VERSION = 2

export type WsTransportState = 'idle' | 'connecting' | 'ws_open' | 'ws_degraded' | 'offline'
export type WsTransportListener = (state: WsTransportState, reason?: string) => void

const PING_INTERVAL_MS = 20_000
const PONG_TIMEOUT_MS = 15_000
const VISIBILITY_PROBE_TIMEOUT_MS = 8_000
const MOBILE_WAKE_PROBE_TIMEOUT_MS = 2_500
const CONNECT_HANDSHAKE_TIMEOUT_MS = 10_000
// First-ever WebSocket attempt (before any successful open): fall back to HTTP faster
// when the WebView silently blocks WS handshakes (e.g. 如流 in-app browser).
const FIRST_HANDSHAKE_TIMEOUT_MS = 4_000
const BACKOFF_INITIAL_MS = 400
const BACKOFF_MAX_MS = 8_000
const CLIENT_CAPS_DEBOUNCE_MS = 50
const ACTION_REPLY_TTL_MS = 30_000
const MAX_PENDING_ACTION_REPLIES = 64

export interface KwsHandlers {
  geom?: (m: any) => void
  err?: (m: any) => void
  end?: (m: any) => void
  term_input_ack?: (m: any) => void
  onBinaryFrame?: (frame: DecodedBinaryFrame) => void
  onHelloReady?: (restarted: boolean) => void
  getSinceSeq?: () => number
  wantScrollback?: boolean
  _down?: (reason?: string) => void
  _up?: () => void
  _alive?: () => void
  _offline?: () => void
  _online?: () => void
  node_ip?: string
  name?: string
  window?: number
  pane?: number
}

export interface KwsControlHandlers {
  getAfterSeq?: () => number
  onFrame?: (frame: any) => void
  onBootstrap?: (payload: V21BootstrapPayload) => void
  _up?: () => void
  _down?: () => void
}

export type BinaryFrameHandler = (ftype: number, seq: number, payload: Uint8Array) => void

export interface ClientCapabilitiesMeta {
  kind?: string
  label?: string
  client_actions?: string[]
  active_workspace_id?: string
  focused_group_id?: string
}

export interface ClientActionMeta {
  call_id: string
  origin?: string
  session_id?: string
  block_id?: string
  requested_by?: string
  timeout_ms?: number
}

export interface ClientActionExecResult {
  ok: boolean
  result?: unknown
  error?: string
  code?: string
}

export type ClientActionHandler = (
  action: string,
  args: Record<string, unknown>,
  meta: ClientActionMeta,
) => Promise<ClientActionExecResult> | ClientActionExecResult

export interface ClientPromptReply {
  accepted: boolean
  choice?: unknown
  value?: unknown
  error?: string
  code?: string
}

export type ClientPromptHandler = (
  prompt: V21ClientPromptRequest,
) => Promise<ClientPromptReply> | ClientPromptReply

export type ClientPromptEndedHandler = (callId: string, reason: string) => void

export interface KwsV2Api {
  clientId(): string
  protocolVersion(): number
  pingRttMs(): number | null
  sendControl(frame: Record<string, unknown>): boolean
  announceClientCaps(): boolean
  setClientMetaProvider(provider: () => ClientCapabilitiesMeta): () => void
  setClientActionHandler(handler: ClientActionHandler): () => void
  setClientPromptHandler(handler: ClientPromptHandler): () => void
  setClientPromptEndedHandler(handler: ClientPromptEndedHandler): () => void
  sendTermInput(
    id: string,
    nodeIp: string,
    name: string,
    data: string,
    opts?: { window?: number; pane?: number; clientSeq?: number },
  ): number
  focusTerm(id: string): boolean
  requestScrollback(subId: number, beforeLine: number | null, count?: number, epoch?: number): boolean
  sendTermResize(subId: number, payload: TermResizeFrame): boolean
  resizeTerm(id: string, cols: number, rows: number): boolean
  ownBlock(
    nodeIp: string,
    name: string,
    action: 'take' | 'request' | 'disown',
    dims?: { cols: number; rows: number; pixel_w?: number; pixel_h?: number },
  ): boolean
  pauseTerm(id: string): boolean
  resumeTerm(id: string, sinceSeq?: number): boolean
  sendBinary(ftype: number, subId: number, seq: number, payload: Uint8Array): boolean
  onBinary(subId: number, handler: BinaryFrameHandler): () => void
  forceReconnect(): void
}

const CONTROL_FRAMES = new Set([
  'hello',
  'welcome',
  'event',
  'response',
  'roster',
  'roster_snapshot',
  'roster_update',
  'projection_update',
  'command_receipt',
  'capabilities',
  'activity',
  'activity_update',
  'own_block_update',
  'undo_close',
  'undo_close_update',
  'ui_prompt',
  'ui_prompt_resolved',
  'layout_sync',
  'layout_tree',
  'open_url',
])

function getPreferHttpStorages(): StorageLike[] {
  const out: StorageLike[] = []
  try {
    if (typeof localStorage !== 'undefined') out.push(localStorage)
  } catch {
    /* storage blocked */
  }
  try {
    if (typeof sessionStorage !== 'undefined') out.push(sessionStorage)
  } catch {
    /* storage blocked */
  }
  return out
}

function readPreferHttpSessionFlag(): boolean {
  return getPreferHttpStorages().some((s) => readPreferHttpFlag(s))
}

function persistPreferHttpFlag(): void {
  for (const s of getPreferHttpStorages()) writePreferHttpFlag(s)
}

function makeAbortController(): AbortController | null {
  try {
    return typeof AbortController !== 'undefined' ? new AbortController() : null
  } catch {
    return null
  }
}

function isAbortError(err: unknown): boolean {
  return Boolean(err && typeof err === 'object' && (err as { name?: string }).name === 'AbortError')
}

function generateInstanceId(): string {
  const rand =
    typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function'
      ? crypto.randomUUID().replace(/-/g, '').slice(0, 16)
      : Math.random().toString(36).slice(2, 16)
  return `web_${rand}`
}

function makeKws() {
  let ws: WebSocket | null = null
  // HTTP long-poll fallback transport state. Used when WebSocket is unavailable or its
  // handshake never opens (e.g. 如流 Infoflow in-app browser WebViews); the v2.1 session
  // protocol on top is identical to `/ws`.
  let preferHttp = readPreferHttpSessionFlag()
  let httpSid: string | null = null
  let httpConnecting = false
  let httpTransportOpen = false
  let httpGeneration = 0
  let httpOpenAbort: AbortController | null = null
  let httpPollAbort: AbortController | null = null
  let httpSendAbort: AbortController | null = null
  let httpFlushing = false
  let httpFlushTimer: ReturnType<typeof setTimeout> | null = null
  const httpOutQueue: HttpOutboundFrame[] = []
  let httpOutQueueBytes = 0
  let connected = false
  let helloReady = false
  let transportState: WsTransportState = 'idle'
  let everOpened = false
  let consecutiveFailures = 0
  let connectStartedAt = 0
  let openedAt = 0
  const transportListeners = new Set<WsTransportListener>()
  let backoff = BACKOFF_INITIAL_MS
  let reconnectTimer: ReturnType<typeof setTimeout> | null = null
  let connectTimeout: ReturnType<typeof setTimeout> | null = null
  let pingInterval: ReturnType<typeof setInterval> | null = null
  let pongTimeout: ReturnType<typeof setTimeout> | null = null
  let lastPingTs = 0
  let pendingPingSentAt = 0
  let lastRxAt = 0
  let rttMs: number | null = null

  let negotiatedProto = PROTOCOL_VERSION
  let currentClientId = ''
  const instanceId = generateInstanceId()
  let reconnectToken = ''
  let lastBootId = ''
  let lastEventSeq = 0
  let nextReqNum = 1
  let nextSubId = 1
  let nextClientSeq = 1
  let browserListenersWired = false
  let clientMetaProvider: (() => ClientCapabilitiesMeta) | null = null
  let clientActionHandler: ClientActionHandler | null = null
  let clientPromptHandler: ClientPromptHandler | null = null
  let clientPromptEndedHandler: ClientPromptEndedHandler | null = null
  let capsDebounceTimer: ReturnType<typeof setTimeout> | null = null
  let lastFocusedSubId: string | null = null
  const pendingActionReplies: Array<{ frame: V21ClientReplyFrame; expiresAt: number }> = []
  const activePromptCalls = new Set<string>()
  const notifiedControlSubs = new Set<string>()

  const subs = new Map<string, KwsHandlers>()
  const pausedSubs = new Set<string>()
  const idToSubNum = new Map<string, number>()
  const subNumToId = new Map<number, string>()
  const controlSubs = new Map<string, KwsControlHandlers>()
  const binaryListeners = new Map<number, Set<BinaryFrameHandler>>()

  function clearCapsDebounce() {
    if (capsDebounceTimer) {
      clearTimeout(capsDebounceTimer)
      capsDebounceTimer = null
    }
  }

  function setTransportState(next: WsTransportState, reason?: string): void {
    if (next === transportState) return
    const prev = transportState
    transportState = next
    trackTelemetry('ws_transport_state', {
      from: prev,
      to: next,
      ...(reason ? { reason } : {}),
      consecutive_failures: consecutiveFailures,
      ever_opened: everOpened,
    })
    for (const fn of transportListeners) {
      try {
        fn(next, reason)
      } catch {
        /* ignore listener throw */
      }
    }
  }

  function httpMode(): boolean {
    return preferHttp || typeof WebSocket !== 'function'
  }

  function enablePreferHttp(): void {
    if (preferHttp) return
    preferHttp = true
    persistPreferHttpFlag()
    trackTelemetry('transport_fallback_http', { transport: 'http' })
  }

  // Single liveness/open predicate for both transports (WS readyState === OPEN vs HTTP session open).
  function transportOpen(): boolean {
    if (httpMode()) return httpTransportOpen && httpSid !== null
    return Boolean(ws && ws.readyState === WebSocket.OPEN)
  }

  function httpHeaders(withJson = false): Record<string, string> {
    return httpAuthHeaders(getToken(), withJson)
  }

  function sendClientCapsIfChanged(): boolean {
    // Removed in v2.1 control protocol (capabilities are advertised in ControlHello).
    void clientMetaProvider
    return false
  }

  function scheduleClientCaps(): boolean {
    if (!connected || !transportOpen()) return false
    if (capsDebounceTimer) return true
    capsDebounceTimer = setTimeout(() => {
      capsDebounceTimer = null
      sendClientCapsIfChanged()
    }, CLIENT_CAPS_DEBOUNCE_MS)
    return true
  }

  function enqueueOrSendActionReply(reply: V21ClientReplyFrame): void {
    if (connected && helloReady && rawsend(reply)) return
    const now = Date.now()
    for (let i = pendingActionReplies.length - 1; i >= 0; i--) {
      if (
        pendingActionReplies[i].expiresAt <= now ||
        pendingActionReplies[i].frame.payload.call_id === reply.payload.call_id
      ) {
        pendingActionReplies.splice(i, 1)
      }
    }
    if (pendingActionReplies.length >= MAX_PENDING_ACTION_REPLIES) {
      pendingActionReplies.shift()
    }
    pendingActionReplies.push({
      frame: reply,
      expiresAt: now + ACTION_REPLY_TTL_MS,
    })
    if (!ws && !reconnectTimer) {
      connect()
    }
  }

  function flushPendingActionReplies(): void {
    if (pendingActionReplies.length === 0) return
    if (!connected || !helloReady || !transportOpen()) return
    const now = Date.now()
    while (pendingActionReplies.length > 0) {
      const head = pendingActionReplies[0]
      if (head.expiresAt <= now) {
        pendingActionReplies.shift()
        continue
      }
      if (!rawsend(head.frame)) break
      pendingActionReplies.shift()
    }
  }

  function notifyControlSubUp(id: string, ch: KwsControlHandlers): void {
    if (notifiedControlSubs.has(id)) return
    notifiedControlSubs.add(id)
    try {
      ch._up?.()
    } catch {
      /* ignore */
    }
  }

  function handleIncomingClientPerform(req: V21ClientPerformPayload) {
    const callId = req.call_id.trim()
    if (!callId) return
    // Converge `client.perform("ui.prompt")` onto the same `<ClientPromptDialog />`
    // path as `client_prompt_requested` so CLI 2FA confirmations open in-app seamlessly.
    if (req.action === 'ui.prompt') {
      const promptReq = normalizeClientPromptRequest(callId, req.args, {
        sessionId: req.session_id,
        timeoutMs: req.timeout_ms,
        now: Date.now(),
      })
      handleIncomingClientPrompt(promptReq)
      return
    }
    let replied = false
    const sendReply = (res: ClientActionExecResult) => {
      if (replied) return
      replied = true
      const reqId = `reply_${nextReqNum++}`
      if (res?.ok) {
        enqueueOrSendActionReply(
          buildClientReplyFrame(reqId, callId, {
            ok: true,
            result: res.result !== undefined ? res.result : { ok: true },
          }),
        )
      } else {
        enqueueOrSendActionReply(
          buildClientReplyFrame(reqId, callId, {
            ok: false,
            code: res?.code || 'internal',
            message:
              res?.error !== undefined && res.error !== null && String(res.error)
                ? String(res.error)
                : 'client action failed',
          }),
        )
      }
    }

    const handler = clientActionHandler
    if (!handler) {
      sendReply({
        ok: false,
        code: 'not_supported',
        error: 'Browser client action handler not initialized',
      })
      return
    }
    const meta: ClientActionMeta = {
      call_id: callId,
      origin: req.origin,
      session_id: req.session_id,
      block_id: req.block_id,
      requested_by: req.requested_by,
      timeout_ms: req.timeout_ms,
    }
    try {
      Promise.resolve()
        .then(() => handler(req.action, req.args, meta))
        .then(
          (res) =>
            sendReply(
              res && typeof res === 'object' ? res : { ok: true, result: res },
            ),
          (err) => {
            const msg = err instanceof Error ? err.message : String(err || 'client action failed')
            sendReply({ ok: false, code: 'internal', error: msg })
          },
        )
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err || 'client action failed')
      sendReply({ ok: false, code: 'internal', error: msg })
    }
  }

  function handleIncomingClientPrompt(req: V21ClientPromptRequest) {
    const callId = req.call_id.trim()
    if (!callId) return
    const effectiveTimeoutMs =
      typeof req.timeout_ms === 'number' && req.timeout_ms > 0 ? req.timeout_ms : 28_000
    const stampedReq: V21ClientPromptRequest =
      typeof req.deadlineAt === 'number' && Number.isFinite(req.deadlineAt)
        ? req
        : {
            ...req,
            timeout_ms: req.timeout_ms ?? effectiveTimeoutMs,
            deadlineAt: Date.now() + effectiveTimeoutMs,
          }
    activePromptCalls.add(callId)
    const sendReply = (res: ClientPromptReply) => {
      if (!activePromptCalls.delete(callId)) return
      const reqId = `reply_${nextReqNum++}`
      if (res?.error) {
        enqueueOrSendActionReply(
          buildClientReplyFrame(reqId, callId, {
            ok: false,
            code: res.code || 'internal',
            message: res.error,
          }),
        )
        return
      }
      const payloadResult: Record<string, unknown> = {
        accepted: Boolean(res?.accepted),
      }
      if (res?.choice !== undefined) payloadResult.choice = res.choice
      if (res?.value !== undefined) payloadResult.value = res.value
      enqueueOrSendActionReply(
        buildClientReplyFrame(reqId, callId, {
          ok: true,
          result: payloadResult,
        }),
      )
    }

    const handler = clientPromptHandler
    if (!handler) {
      sendReply({ accepted: false })
      return
    }
    try {
      Promise.resolve()
        .then(() => handler(stampedReq))
        .then(
          (res) =>
            sendReply(
              res && typeof res === 'object' ? res : { accepted: Boolean(res) },
            ),
          (err) => {
            const msg = err instanceof Error ? err.message : String(err || 'client prompt failed')
            sendReply({ accepted: false, code: 'internal', error: msg })
          },
        )
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err || 'client prompt failed')
      sendReply({ accepted: false, code: 'internal', error: msg })
    }
  }

  function allocSubNum(id: string): number {
    const existing = idToSubNum.get(id)
    if (existing !== undefined) return existing
    for (let tries = 0; tries < 65535; tries++) {
      const candidate = nextSubId
      nextSubId = nextSubId >= 65535 ? 1 : nextSubId + 1
      if (!subNumToId.has(candidate)) {
        idToSubNum.set(id, candidate)
        subNumToId.set(candidate, id)
        return candidate
      }
    }
    return 0
  }

  function releaseSubNum(id: string): void {
    const num = idToSubNum.get(id)
    if (num !== undefined) {
      idToSubNum.delete(id)
      subNumToId.delete(num)
    }
  }

  // Native Unified WS v2.1 endpoint: `/ws?token=...`
  const wsUrl = () => {
    const params = new URLSearchParams()
    const tok = getToken()
    if (tok) params.set('token', tok)
    const qs = params.toString()
    return (
      (location.protocol === 'https:' ? 'wss:' : 'ws:') +
      '//' +
      location.host +
      BASE +
      '/ws' +
      (qs ? '?' + qs : '')
    )
  }

  function isDocumentHidden(): boolean {
    return typeof document !== 'undefined' && document.hidden === true
  }

  function clearConnectTimeout() {
    if (connectTimeout) {
      clearTimeout(connectTimeout)
      connectTimeout = null
    }
  }

  function clearPongTimeout() {
    if (pongTimeout) {
      clearTimeout(pongTimeout)
      pongTimeout = null
    }
    pendingPingSentAt = 0
  }

  function clearHeartbeat() {
    if (pingInterval) {
      clearInterval(pingInterval)
      pingInterval = null
    }
    clearPongTimeout()
  }

  // Passive any-frame liveness: any inbound binary or text frame proves the link is alive.
  function markFrameReceived() {
    lastRxAt = Date.now()
    if (pongTimeout) {
      clearPongTimeout()
    }
  }

  function sendPing(timeoutMs: number = PONG_TIMEOUT_MS, forceReset = false) {
    if (!connected || !transportOpen()) return
    if (isDocumentHidden()) {
      clearPongTimeout()
      return
    }
    if (forceReset) clearPongTimeout()
    const ts = Date.now()
    lastPingTs = ts
    rawsend({ t: 'ping', ts })
    if (!pongTimeout) {
      const targetSock = ws
      const targetHttp = httpMode()
      const targetGen = httpGeneration
      pendingPingSentAt = ts
      pongTimeout = setTimeout(() => {
        pongTimeout = null
        if (targetHttp) {
          if (targetGen !== httpGeneration || !connected) return
        } else if (ws !== targetSock) return
        if (isDocumentHidden()) {
          pendingPingSentAt = 0
          return
        }
        if (lastRxAt >= pendingPingSentAt) {
          pendingPingSentAt = 0
          return
        }
        pendingPingSentAt = 0
        trackTelemetry('ws_heartbeat_timeout', {
          timeout_ms: timeoutMs,
          rtt_ms: rttMs,
          transport: targetHttp ? 'http' : 'ws',
        })
        if (targetHttp) {
          handleHttpDropped('Heartbeat timeout', 4000)
          return
        }
        if (!targetSock) return
        try {
          targetSock.close(4000, 'ping timeout')
        } catch {
          /* ignore */
        }
        handleDropped(targetSock, 'Heartbeat timeout', 4000)
      }, timeoutMs)
    }
  }

  function startHeartbeat() {
    clearHeartbeat()
    pingInterval = setInterval(() => {
      if (isDocumentHidden()) {
        clearPongTimeout()
        return
      }
      sendPing(PONG_TIMEOUT_MS, false)
    }, PING_INTERVAL_MS)
  }

  function wakeProbeTimeoutMs(): number {
    return isMobileTerminalEnv() ? MOBILE_WAKE_PROBE_TIMEOUT_MS : VISIBILITY_PROBE_TIMEOUT_MS
  }

  function probeOrReconnectOnWake(forceFastMobileProbe = false) {
    clearPongTimeout()
    if (!subs.size && !controlSubs.size) return
    backoff = BACKOFF_INITIAL_MS
    if (!connected || !transportOpen()) {
      if (reconnectTimer) {
        clearTimeout(reconnectTimer)
        reconnectTimer = null
      }
      if (httpMode()) {
        if (httpSid || httpConnecting || httpTransportOpen) {
          closeHttpTransport()
          connected = false
          helloReady = false
          notifiedControlSubs.clear()
          clearCapsDebounce()
          clearConnectTimeout()
          clearHeartbeat()
        }
        connect()
      } else {
        if (ws && ws.readyState !== WebSocket.OPEN) {
          const stale = ws
          ws = null
          connected = false
          clearConnectTimeout()
          clearHeartbeat()
          try {
            stale.close(4001, 'wake reconnect')
          } catch {
            /* ignore */
          }
        }
        connect()
      }
    } else {
      const timeoutMs = forceFastMobileProbe ? MOBILE_WAKE_PROBE_TIMEOUT_MS : wakeProbeTimeoutMs()
      sendPing(timeoutMs, true)
    }
  }

  function wireBrowserNetworkListeners() {
    if (browserListenersWired || typeof window === 'undefined') return
    browserListenersWired = true

    window.addEventListener('offline', () => {
      clearPongTimeout()
      trackTelemetry('net_offline')
      setTransportState('offline', 'navigator_offline')
      for (const [, h] of subs) {
        h._offline?.()
        h._down?.('No internet connection')
      }
      for (const [, ch] of controlSubs) ch._down?.()
    })

    window.addEventListener('online', () => {
      trackTelemetry('net_online')
      consecutiveFailures = 0
      for (const [, h] of subs) h._online?.()
      backoff = BACKOFF_INITIAL_MS
      if (reconnectTimer) {
        clearTimeout(reconnectTimer)
        reconnectTimer = null
      }
      if (!connected || !transportOpen()) {
        if (httpMode()) {
          if (httpSid || httpConnecting || httpTransportOpen) {
            closeHttpTransport()
            connected = false
            helloReady = false
          }
          if (subs.size || controlSubs.size) connect()
        } else {
          if (ws) {
            const stale = ws
            ws = null
            clearConnectTimeout()
            try {
              stale.close()
            } catch {
              /* ignore */
            }
          }
          if (subs.size || controlSubs.size) connect()
        }
      } else {
        sendPing(wakeProbeTimeoutMs(), true)
      }
    })

    window.addEventListener('pageshow', (ev) => {
      if (ev.persisted) {
        trackTelemetry('page_show_bfcache')
        probeOrReconnectOnWake(true)
      }
    })

    try {
      const conn = (navigator as unknown as {
        connection?: { addEventListener?: (type: string, fn: () => void) => void; effectiveType?: string; type?: string }
      }).connection
      conn?.addEventListener?.('change', () => {
        trackTelemetry('net_change', {
          ...(conn.effectiveType ? { effective_type: conn.effectiveType } : {}),
          ...(conn.type ? { type: conn.type } : {}),
        })
        if (typeof document !== 'undefined' && document.hidden) return
        consecutiveFailures = 0
        probeOrReconnectOnWake(isMobileTerminalEnv())
      })
    } catch {
      /* ignore unsupported navigator.connection */
    }

    if (typeof document !== 'undefined') {
      document.addEventListener('visibilitychange', () => {
        trackTelemetry('page_visibility', { state: document.visibilityState })
        if (document.visibilityState !== 'visible') {
          clearPongTimeout()
          return
        }
        probeOrReconnectOnWake()
      })
      document.addEventListener('freeze', () => clearPongTimeout())
      document.addEventListener('resume', () => {
        if (document.visibilityState === 'visible') {
          probeOrReconnectOnWake()
        }
      })
    }
  }

  function dispatchBinaryFrame(buf: ArrayBuffer) {
    const frame = unpackFrame(buf)
    if (!frame) return

    // Echo binary PING (0x09) if received from server
    if (frame.ftype === FTYPE_PING) {
      if (frame.payload.byteLength === 8 && frame.subId === 0) {
        // Only reply if we didn't originate it or handle RTT cleanly
        for (const [, h] of subs) {
          try {
            h._alive?.()
          } catch {
            /* ignore */
          }
        }
      }
      return
    }

    const direct = binaryListeners.get(frame.subId)
    if (direct) {
      for (const fn of direct) {
        try {
          fn(frame.ftype, frame.seq, frame.payload)
        } catch {
          /* ignore */
        }
      }
    }
    if (frame.subId !== 0) {
      const wildcard = binaryListeners.get(0)
      if (wildcard) {
        for (const fn of wildcard) {
          try {
            fn(frame.ftype, frame.seq, frame.payload)
          } catch {
            /* ignore */
          }
        }
      }
    }

    const id = subNumToId.get(frame.subId)
    if (id) {
      const h = subs.get(id)
      if (h?.onBinaryFrame) {
        try {
          h.onBinaryFrame(frame)
        } catch {
          /* ignore */
        }
      }
    }
  }

  function sendSubFrame(id: string, h: KwsHandlers) {
    const subId = allocSubNum(id)
    const sinceSeq = Math.max(0, Math.floor(h.getSinceSeq?.() ?? 0))
    rawsend({
      t: 'sub',
      id,
      sub_id: subId,
      node_ip: h.node_ip,
      name: h.name,
      since_seq: sinceSeq,
      want_scrollback: h.wantScrollback ?? false,
      ...(h.window !== undefined ? { window: h.window } : {}),
      ...(h.pane !== undefined ? { pane: h.pane } : {}),
    })
  }

  function clearActivePromptsOnDisconnect(): void {
    if (activePromptCalls.size === 0) return
    const droppedPromptIds = Array.from(activePromptCalls)
    activePromptCalls.clear()
    const droppedSet = new Set(droppedPromptIds)
    for (let i = pendingActionReplies.length - 1; i >= 0; i--) {
      if (droppedSet.has(pendingActionReplies[i].frame.payload.call_id)) {
        pendingActionReplies.splice(i, 1)
      }
    }
    for (const callId of droppedPromptIds) {
      try {
        clientPromptEndedHandler?.(callId, 'disconnected')
      } catch {
        /* ignore */
      }
    }
  }

  // Shared drop state reset + notification used by both WS and HTTP transports.
  function dropTransport(
    reason: string | undefined,
    closeCode: number | undefined,
    wasOpen: boolean,
    transport: 'ws' | 'http',
  ) {
    const now = Date.now()
    const durationMs =
      wasOpen && openedAt > 0 ? now - openedAt : connectStartedAt > 0 ? now - connectStartedAt : 0
    connected = false
    helloReady = false
    notifiedControlSubs.clear()
    clearCapsDebounce()
    clearConnectTimeout()
    clearHeartbeat()
    clearActivePromptsOnDisconnect()
    if (!wasOpen) consecutiveFailures += 1
    const offline = typeof navigator !== 'undefined' && navigator.onLine === false
    const why = offline ? 'No internet connection' : reason
    trackTelemetry('ws_close', {
      code: closeCode ?? 0,
      reason: why || '',
      was_open: wasOpen,
      duration_ms: durationMs,
      consecutive_failures: consecutiveFailures,
      transport,
    })
    setTransportState(offline ? 'offline' : 'connecting', why || 'ws_dropped')
    for (const [, h] of subs) h._down?.(why)
    for (const [, ch] of controlSubs) ch._down?.()
    schedule()
  }

  function handleDropped(sock: WebSocket, reason?: string, closeCode?: number) {
    if (ws !== sock) return
    const wasOpen = connected
    ws = null
    if (!wasOpen && !everOpened) {
      // Handshake never opened on this client (blocked WebSocket in an in-app WebView):
      // switch to the HTTP fallback for the rest of the tab session and retry promptly.
      enablePreferHttp()
      backoff = HTTP_FALLBACK_BACKOFF_MS
    }
    dropTransport(reason, closeCode, wasOpen, 'ws')
  }

  // ---- HTTP long-poll fallback transport ------------------------------------------------

  function clearHttpOutbound(): void {
    if (httpFlushTimer) {
      clearTimeout(httpFlushTimer)
      httpFlushTimer = null
    }
    httpOutQueue.length = 0
    httpOutQueueBytes = 0
    httpFlushing = false
    if (httpSendAbort) {
      const ctrl = httpSendAbort
      httpSendAbort = null
      try {
        ctrl.abort()
      } catch {
        /* ignore */
      }
    }
  }

  function abortHttpInflight(): void {
    for (const ctrl of [httpOpenAbort, httpPollAbort]) {
      if (!ctrl) continue
      try {
        ctrl.abort()
      } catch {
        /* ignore */
      }
    }
    httpOpenAbort = null
    httpPollAbort = null
  }

  function postHttpClose(sid: string): void {
    if (typeof fetch !== 'function') return
    try {
      void fetch(httpTransportUrl(BASE, 'close', sid), {
        method: 'POST',
        headers: httpHeaders(false),
        keepalive: true,
      }).catch(() => {})
    } catch {
      /* ignore */
    }
  }

  // Close an active HTTP session (idle / wake / online / forceReconnect): abort poll, bump
  // generation, fire-and-forget server close, reset session state and outbound queue.
  function closeHttpTransport(): void {
    httpGeneration += 1
    httpConnecting = false
    abortHttpInflight()
    const sid = httpSid
    httpSid = null
    httpTransportOpen = false
    clearHttpOutbound()
    if (sid) postHttpClose(sid)
  }

  function handleHttpDropped(reason?: string, closeCode?: number): void {
    const wasOpen = connected
    httpGeneration += 1
    httpConnecting = false
    abortHttpInflight()
    const sid = httpSid
    httpSid = null
    httpTransportOpen = false
    clearHttpOutbound()
    if (sid) postHttpClose(sid)
    dropTransport(reason, closeCode, wasOpen, 'http')
  }

  function enqueueHttpOutbound(frame: HttpOutboundFrame): boolean {
    if (!connected || !httpTransportOpen || !httpSid) return false
    httpOutQueue.push(frame)
    httpOutQueueBytes += httpFrameByteSize(frame)
    if (
      httpOutQueue.length >= HTTP_SEND_IMMEDIATE_FRAMES ||
      httpOutQueueBytes >= HTTP_SEND_IMMEDIATE_BYTES
    ) {
      void flushHttpOutbound()
      return true
    }
    if (!httpFlushTimer) {
      httpFlushTimer = setTimeout(() => {
        httpFlushTimer = null
        void flushHttpOutbound()
      }, HTTP_SEND_FLUSH_MS)
    }
    return true
  }

  // Serialized outbound flush: one POST in flight at a time; frames queued meanwhile are
  // drained by the next loop iteration.
  async function flushHttpOutbound(): Promise<void> {
    if (httpFlushTimer) {
      clearTimeout(httpFlushTimer)
      httpFlushTimer = null
    }
    if (httpFlushing) return
    if (!connected || !httpTransportOpen || !httpSid) return
    if (httpOutQueue.length === 0) return
    httpFlushing = true
    const gen = httpGeneration
    try {
      while (
        httpOutQueue.length > 0 &&
        gen === httpGeneration &&
        connected &&
        httpTransportOpen &&
        httpSid
      ) {
        const sid = httpSid
        const batch = takeHttpOutboundBatch(httpOutQueue)
        httpOutQueueBytes = 0
        for (const f of httpOutQueue) httpOutQueueBytes += httpFrameByteSize(f)
        const ctrl = makeAbortController()
        httpSendAbort = ctrl
        let res: Response
        try {
          res = await fetch(httpTransportUrl(BASE, 'send', sid), {
            method: 'POST',
            headers: httpHeaders(true),
            body: JSON.stringify({ frames: batch }),
            ...(ctrl ? { signal: ctrl.signal } : {}),
            cache: 'no-store',
          })
        } catch (err) {
          if (httpSendAbort === ctrl) httpSendAbort = null
          if (gen !== httpGeneration) return
          if (ctrl?.signal.aborted && isAbortError(err)) return
          handleHttpDropped('Connection error', 1006)
          return
        }
        if (httpSendAbort === ctrl) httpSendAbort = null
        if (gen !== httpGeneration) return
        if (!res.ok) {
          // Drop and clear the queue; never infinitely requeue a failed batch.
          handleHttpDropped('Connection error', 1006)
          return
        }
        try {
          await res.arrayBuffer()
        } catch {
          /* ignore body drain errors */
        }
      }
    } finally {
      if (gen === httpGeneration) httpFlushing = false
    }
  }

  function connectHttp() {
    wireBrowserNetworkListeners()
    if (httpConnecting || httpTransportOpen || httpSid) return
    if (typeof fetch !== 'function') {
      setTransportState('ws_degraded', 'http_unsupported')
      return
    }
    if (typeof navigator !== 'undefined' && navigator.onLine === false) {
      setTransportState('offline', 'navigator_offline')
      return
    }
    httpConnecting = true
    const gen = ++httpGeneration
    connectStartedAt = Date.now()
    openedAt = 0
    setTransportState('connecting')
    trackTelemetry('ws_connect_start', {
      attempt: consecutiveFailures + 1,
      ever_opened: everOpened,
      transport: 'http',
    })

    // ControlHello is the open request body: the daemon feeds it as the first inbound frame,
    // so no separate hello send is needed once the session opens.
    const meta = clientMetaProvider?.()
    const advertisedFeatures = Array.from(
      new Set(['app.open', 'ui.prompt', ...(meta?.client_actions ?? [])]),
    )
    const hello = buildControlHelloFrame({
      instanceId,
      version: '0.8.2',
      label: meta?.label || 'Kore Web',
      reconnectToken: reconnectToken || undefined,
      lastEventSeq,
      features: advertisedFeatures,
    })
    const ctrl = makeAbortController()
    httpOpenAbort = ctrl
    const timeout = setTimeout(() => {
      try {
        ctrl?.abort()
      } catch {
        /* ignore */
      }
    }, HTTP_OPEN_TIMEOUT_MS)

    void (async () => {
      let res: Response | null = null
      let failure: unknown = null
      try {
        res = await fetch(httpTransportUrl(BASE, 'open'), {
          method: 'POST',
          headers: httpHeaders(true),
          body: JSON.stringify(hello),
          ...(ctrl ? { signal: ctrl.signal } : {}),
          cache: 'no-store',
        })
      } catch (err) {
        failure = err
      }
      clearTimeout(timeout)
      if (httpOpenAbort === ctrl) httpOpenAbort = null
      if (gen !== httpGeneration) return
      if (!res) {
        httpConnecting = false
        consecutiveFailures += 1
        trackTelemetry('http_error', {
          phase: 'open',
          aborted: Boolean(ctrl?.signal.aborted),
          message: failure instanceof Error ? failure.message : String(failure || 'http_open_failed'),
          transport: 'http',
        })
        schedule()
        return
      }
      let body: { ok?: boolean; sid?: string; code?: string; error?: string } | null = null
      try {
        body = (await res.json()) as { ok?: boolean; sid?: string; code?: string; error?: string }
      } catch {
        body = null
      }
      if (gen !== httpGeneration) {
        // The open completed after a close/forceReconnect: release the server session.
        if (res.ok && body && typeof body.sid === 'string' && body.sid) postHttpClose(body.sid)
        return
      }
      if (!res.ok || !body || body.ok !== true || typeof body.sid !== 'string' || !body.sid) {
        httpConnecting = false
        consecutiveFailures += 1
        trackTelemetry('http_error', {
          phase: 'open',
          status: res.status,
          ...(body?.code ? { code: body.code } : {}),
          transport: 'http',
        })
        schedule()
        return
      }
      httpConnecting = false
      httpSid = body.sid
      httpTransportOpen = true
      connected = true
      helloReady = false
      const now = Date.now()
      openedAt = now
      everOpened = true
      consecutiveFailures = 0
      lastRxAt = now
      backoff = BACKOFF_INITIAL_MS
      setTransportState('ws_open')
      trackTelemetry('ws_open', {
        handshake_ms: connectStartedAt > 0 ? now - connectStartedAt : 0,
        transport: 'http',
      })
      void httpPollLoop(gen)
    })()
  }

  async function httpPollLoop(gen: number): Promise<void> {
    while (gen === httpGeneration && httpTransportOpen && httpSid) {
      const sid = httpSid
      const ctrl = makeAbortController()
      httpPollAbort = ctrl
      let res: Response | null = null
      let failure: unknown = null
      try {
        res = await fetch(httpTransportUrl(BASE, 'poll', sid), {
          method: 'GET',
          headers: httpHeaders(false),
          ...(ctrl ? { signal: ctrl.signal } : {}),
          cache: 'no-store',
        })
      } catch (err) {
        failure = err
      }
      if (httpPollAbort === ctrl) httpPollAbort = null
      if (gen !== httpGeneration) return
      if (!res) {
        // Aborts caused by close/forceReconnect already bumped the generation above.
        if (ctrl?.signal.aborted || isAbortError(failure)) return
        handleHttpDropped('Connection error', 1006)
        return
      }
      if (!res.ok) {
        // 404/410: session gone; 401/403: auth rejected. Drop; schedule() re-opens with backoff.
        if (res.status === 401 || res.status === 403) {
          handleHttpDropped('Unauthorized', 1008)
        } else {
          handleHttpDropped('Connection error', 1006)
        }
        return
      }
      let body: { ok?: boolean; frames?: HttpPollFrame[]; closed?: boolean; more?: boolean } | null =
        null
      try {
        body = (await res.json()) as {
          ok?: boolean
          frames?: HttpPollFrame[]
          closed?: boolean
          more?: boolean
        }
      } catch {
        body = null
      }
      if (gen !== httpGeneration) return
      if (!body || body.ok !== true) {
        handleHttpDropped('Connection error', 1006)
        return
      }
      const frames = Array.isArray(body.frames) ? body.frames : []
      for (const frame of frames) {
        if (gen !== httpGeneration) return
        if (!frame || typeof frame !== 'object') continue
        markFrameReceived()
        if (frame.t === 'text') {
          if (typeof frame.d === 'string') handleServerText(frame.d)
        } else if (frame.t === 'bin') {
          if (typeof frame.d === 'string') {
            try {
              dispatchBinaryFrame(b64DecodeToArrayBuffer(frame.d))
            } catch {
              /* ignore malformed base64 */
            }
          }
        } else if (frame.t === 'close') {
          const code = typeof frame.code === 'number' ? frame.code : 1000
          const reason = httpCloseReason(code, typeof frame.reason === 'string' ? frame.reason : '')
          handleHttpDropped(reason, code)
          return
        }
      }
      if (gen !== httpGeneration) return
      if (body.closed === true) {
        handleHttpDropped(undefined, 1000)
        return
      }
    }
  }

  // Shared JSON text-frame handler for both WS onmessage and HTTP poll frames.
  function handleServerText(raw: string) {
    let m: any
    try {
      m = JSON.parse(raw)
    } catch {
      return
    }
    if (!m || typeof m !== 'object') return

    if (m.t === 'pong') {
      clearPongTimeout()
      const sent = typeof m.ts === 'number' ? m.ts : lastPingTs
      if (sent > 0) rttMs = Math.max(0, Date.now() - sent)
      for (const [, h] of subs) {
        try {
          h._alive?.()
        } catch {
          /* ignore */
        }
      }
      return
    }
    if (m.t === 'ping') {
      rawsend({ t: 'pong', ts: m.ts ?? Date.now() })
      return
    }

    if (m.t === 'hello' || m.t === 'welcome') {
      if (typeof m.proto === 'number') negotiatedProto = m.proto
      else if (typeof m.protocol_version === 'number') negotiatedProto = m.protocol_version
      const cid =
        (typeof m.client?.id === 'string' && m.client.id) ||
        (typeof m.client_id === 'string' && m.client_id) ||
        ''
      if (cid) {
        currentClientId = cid
        setTelemetryClientId(currentClientId)
      }
      if (typeof m.client?.reconnect_token === 'string' && m.client.reconnect_token) {
        reconnectToken = m.client.reconnect_token
      }
      const incomingBootId = typeof m.boot_id === 'string' ? m.boot_id : ''
      const restarted = Boolean(lastBootId && incomingBootId && incomingBootId !== lastBootId)
      if (incomingBootId) lastBootId = incomingBootId
      if (restarted) {
        lastEventSeq = 0
      } else if (typeof m.client?.next_seq === 'number' && m.client.next_seq > 1) {
        lastEventSeq = Math.max(lastEventSeq, m.client.next_seq - 1)
      }

      if (!helloReady) {
        helloReady = true
        startHeartbeat()
        flushPendingActionReplies()

        // Flush terminal subscriptions only AFTER ControlWelcome completes
        for (const [id, h] of subs) {
          try {
            h.onHelloReady?.(restarted)
          } catch {
            /* ignore */
          }
          sendSubFrame(id, h)
          if (pausedSubs.has(id)) {
            rawsend({ t: 'term_pause', id })
          }
          h._up?.()
        }
        if (lastFocusedSubId && subs.has(lastFocusedSubId)) {
          rawsend({ t: 'focus', id: lastFocusedSubId })
        }

        if (controlSubs.size > 0) {
          rawsend({
            t: 'request',
            id: `boot_${nextReqNum++}`,
            method: 'session.bootstrap',
            payload: { event_scope: 'all' },
          })
          for (const [id, ch] of controlSubs) notifyControlSubUp(id, ch)
        }
      }
    }

    if (m.t === 'response' && typeof m.id === 'string' && m.id.startsWith('boot_')) {
      if (!m.error && m.payload && typeof m.payload === 'object') {
        for (const [, ch] of controlSubs) {
          try {
            ch.onBootstrap?.(m.payload as V21BootstrapPayload)
          } catch {
            /* ignore */
          }
        }
      }
    }

    if (m.t === 'event') {
      if (typeof m.seq === 'number' && m.seq > lastEventSeq) {
        lastEventSeq = m.seq
      }
      const parsed = parseV21EventFrame(m)
      if (parsed?.kind === 'client_perform_requested') {
        handleIncomingClientPerform(parsed.data)
      } else if (parsed?.kind === 'client_prompt_requested') {
        handleIncomingClientPrompt(parsed.data)
      } else if (parsed?.kind === 'client_prompt_ended') {
        activePromptCalls.delete(parsed.data.call_id)
        try {
          clientPromptEndedHandler?.(parsed.data.call_id, parsed.data.reason)
        } catch {
          /* ignore */
        }
      }
    }

    // Broadcast notifications (`ui_prompt` carries `id` in PROTOCOL_V2.md §2.3!)
    if (m.t === 'ui_prompt' && typeof window !== 'undefined') {
      window.dispatchEvent(new CustomEvent('kore:ui-prompt', { detail: m }))
    }
    if (m.t === 'open_url' && controlSubs.size === 0 && typeof window !== 'undefined') {
      const safeUrl = safeHttpUrl(typeof m.url === 'string' ? m.url : '')
      if (safeUrl) {
        window.dispatchEvent(
          new CustomEvent('kore:open-url', { detail: { url: safeUrl, ts: Date.now() } }),
        )
      }
    }
    if (m.t === 'layout_tree' && controlSubs.size === 0 && typeof window !== 'undefined' && m.tree) {
      window.dispatchEvent(
        new CustomEvent('kore:layout-tree-received', {
          detail: { tree: m.tree, seq: typeof m.seq === 'number' ? m.seq : 0 },
        }),
      )
    }

    if (CONTROL_FRAMES.has(m.t)) {
      for (const [, ch] of controlSubs) {
        try {
          ch.onFrame?.(m)
        } catch {
          /* ignore */
        }
      }
      return
    }

    // Subscription-scoped JSON frames (`term_input_ack`, `geom`, `err`, `end`)
    const resolvedId =
      typeof m.id === 'string' && m.id
        ? m.id
        : typeof m.sub_id === 'number'
          ? subNumToId.get(m.sub_id)
          : undefined
    if (!resolvedId) return

    const h = subs.get(resolvedId)
    const fn = h && (h as any)[m.t]
    if (typeof fn === 'function') {
      try {
        fn(m)
      } catch {
        /* ignore */
      }
    }
  }

  function connect() {
    wireBrowserNetworkListeners()
    if (httpMode()) {
      connectHttp()
      return
    }
    if (ws) return
    if (typeof navigator !== 'undefined' && navigator.onLine === false) {
      setTransportState('offline', 'navigator_offline')
      return
    }
    connectStartedAt = Date.now()
    openedAt = 0
    setTransportState('connecting')
    trackTelemetry('ws_connect_start', {
      attempt: consecutiveFailures + 1,
      ever_opened: everOpened,
      transport: 'ws',
    })
    let sock: WebSocket
    try {
      sock = new WebSocket(wsUrl())
      sock.binaryType = 'arraybuffer'
    } catch (err) {
      consecutiveFailures += 1
      trackTelemetry('ws_error', {
        phase: 'construct',
        message: err instanceof Error ? err.message : String(err || 'ws_construct_failed'),
        transport: 'ws',
      })
      if (!everOpened) {
        enablePreferHttp()
        backoff = HTTP_FALLBACK_BACKOFF_MS
      }
      schedule()
      return
    }
    ws = sock
    clearConnectTimeout()
    connectTimeout = setTimeout(() => {
      connectTimeout = null
      if (ws !== sock || connected) return
      try {
        sock.close(4000, 'connect timeout')
      } catch {
        /* ignore */
      }
      handleDropped(sock, 'Connection timeout', 4000)
    }, everOpened ? CONNECT_HANDSHAKE_TIMEOUT_MS : FIRST_HANDSHAKE_TIMEOUT_MS)

    sock.onopen = () => {
      if (ws !== sock) return
      clearConnectTimeout()
      clearCapsDebounce()
      notifiedControlSubs.clear()
      connected = true
      helloReady = false
      openedAt = Date.now()
      everOpened = true
      consecutiveFailures = 0
      lastRxAt = openedAt
      backoff = BACKOFF_INITIAL_MS
      setTransportState('ws_open')
      trackTelemetry('ws_open', {
        handshake_ms: connectStartedAt > 0 ? openedAt - connectStartedAt : 0,
        transport: 'ws',
      })

      // Mandatory v2.1 ControlHello MUST be the very first frame (strict deny_unknown_fields).
      const meta = clientMetaProvider?.()
      const advertisedFeatures = Array.from(
        new Set(['app.open', 'ui.prompt', ...(meta?.client_actions ?? [])]),
      )
      rawsend(
        buildControlHelloFrame({
          instanceId,
          version: '0.8.2',
          label: meta?.label || 'Kore Web',
          reconnectToken: reconnectToken || undefined,
          lastEventSeq,
          features: advertisedFeatures,
        }),
      )
    }

    sock.onmessage = (ev) => {
      if (ws !== sock) return
      markFrameReceived()

      if (ev.data instanceof ArrayBuffer) {
        dispatchBinaryFrame(ev.data)
        return
      }
      if (typeof Blob !== 'undefined' && ev.data instanceof Blob) {
        void ev.data.arrayBuffer().then(dispatchBinaryFrame).catch(() => {})
        return
      }
      if (typeof ev.data === 'string') handleServerText(ev.data)
    }

    sock.onclose = (ev) => {
      const reason =
        ev.code === 4008
          ? 'Stream fell behind — resyncing…'
          : ev.reason || (ev.code !== 1000 ? `Disconnected (${ev.code})` : undefined)
      handleDropped(sock, reason, ev.code)
    }
    sock.onerror = () => {
      handleDropped(sock, 'Connection error', 1006)
    }
  }

  function schedule() {
    if (
      reconnectTimer ||
      (!subs.size && !controlSubs.size && pendingActionReplies.length === 0)
    ) {
      return
    }
    if (typeof navigator !== 'undefined' && navigator.onLine === false) return
    const jitter = Math.floor(Math.random() * 150)
    reconnectTimer = setTimeout(() => {
      reconnectTimer = null
      connect()
    }, backoff + jitter)
    backoff = Math.min(backoff * 2, BACKOFF_MAX_MS)
  }

  function closeIfIdle() {
    if (subs.size || controlSubs.size || pendingActionReplies.length > 0) return
    clearConnectTimeout()
    clearCapsDebounce()
    clearHeartbeat()
    notifiedControlSubs.clear()
    if (reconnectTimer) {
      clearTimeout(reconnectTimer)
      reconnectTimer = null
    }
    if (httpMode()) {
      if (httpSid || httpConnecting || httpTransportOpen) {
        closeHttpTransport()
        connected = false
        helloReady = false
      }
      return
    }
    if (ws) {
      const sock = ws
      ws = null
      connected = false
      helloReady = false
      try {
        sock.close(1000, 'idle')
      } catch {
        /* ignore */
      }
    }
  }

  function rawsend(obj: unknown): boolean {
    if (httpMode()) {
      if (!connected || !httpTransportOpen || !httpSid) return false
      let raw: string
      try {
        raw = JSON.stringify(obj)
      } catch {
        return false
      }
      return enqueueHttpOutbound(encodeHttpTextFrame(raw))
    }
    if (ws && connected && ws.readyState === WebSocket.OPEN) {
      try {
        ws.send(JSON.stringify(obj))
        return true
      } catch {
        /* fallthrough */
      }
    }
    return false
  }

  function sendBinary(ftype: number, subId: number, seq: number, payload: Uint8Array): boolean {
    if (httpMode()) {
      if (!connected || !helloReady || !httpTransportOpen || !httpSid) return false
      try {
        const frame = packFrame(ftype, subId, seq, payload)
        return enqueueHttpOutbound(encodeHttpBinaryFrame(frame))
      } catch {
        return false
      }
    }
    if (ws && connected && helloReady && ws.readyState === WebSocket.OPEN) {
      try {
        const frame = packFrame(ftype, subId, seq, payload)
        ws.send(frame)
        return true
      } catch {
        /* fallthrough */
      }
    }
    return false
  }

  const api: KwsV2Api & {
    connected(): boolean
    transportState(): WsTransportState
    onTransportChange(fn: WsTransportListener): () => void
    isOnline(): boolean
    subNumFor(id: string): number
    sub(id: string, node_ip: string, name: string, handlers: KwsHandlers): number
    unsub(id: string): void
    subControl(id: string, handlers: KwsControlHandlers): void
    unsubControl(id: string): void
  } = {
    connected: () => connected && helloReady,
    transportState: () => transportState,
    onTransportChange(fn: WsTransportListener): () => void {
      transportListeners.add(fn)
      return () => {
        transportListeners.delete(fn)
      }
    },
    clientId: () => currentClientId,
    protocolVersion: () => negotiatedProto,
    pingRttMs: () => rttMs,
    isOnline: () => (typeof navigator === 'undefined' ? true : navigator.onLine !== false),
    subNumFor: (id: string) => idToSubNum.get(id) ?? 0,

    sendControl(frame: Record<string, unknown>): boolean {
      return rawsend(frame)
    },

    announceClientCaps(): boolean {
      return scheduleClientCaps()
    },

    setClientMetaProvider(provider: () => ClientCapabilitiesMeta): () => void {
      clientMetaProvider = provider
      return () => {
        if (clientMetaProvider === provider) clientMetaProvider = null
      }
    },

    setClientActionHandler(handler: ClientActionHandler): () => void {
      clientActionHandler = handler
      return () => {
        if (clientActionHandler === handler) clientActionHandler = null
      }
    },

    setClientPromptHandler(handler: ClientPromptHandler): () => void {
      clientPromptHandler = handler
      return () => {
        if (clientPromptHandler === handler) clientPromptHandler = null
      }
    },

    setClientPromptEndedHandler(handler: ClientPromptEndedHandler): () => void {
      clientPromptEndedHandler = handler
      return () => {
        if (clientPromptEndedHandler === handler) clientPromptEndedHandler = null
      }
    },

    sendTermInput(
      id: string,
      _nodeIp: string,
      _name: string,
      data: string,
      opts?: { window?: number; pane?: number; clientSeq?: number },
    ): number {
      const clientSeq = opts?.clientSeq && opts.clientSeq > 0 ? opts.clientSeq : nextClientSeq++
      if (!connected || !helloReady || !transportOpen()) return 0

      const subId = idToSubNum.get(id) ?? 0
      if (subId > 0) {
        const ok = sendBinary(FTYPE_TERM_INPUT, subId, clientSeq, encodeUtf8(data))
        return ok ? clientSeq : 0
      }

      const ok = rawsend({
        t: 'term_input',
        id,
        data,
        client_seq: clientSeq,
      })
      return ok ? clientSeq : 0
    },

    focusTerm(id: string): boolean {
      if (!subs.has(id)) return false
      lastFocusedSubId = id
      return helloReady ? rawsend({ t: 'focus', id }) : false
    },

    requestScrollback(subId: number, beforeLine: number | null, count = 250, epoch?: number): boolean {
      if (subId <= 0 || !helloReady) return false
      const clamped = Math.max(1, Math.min(2000, Math.floor(count)))
      return sendBinary(
        FTYPE_TERM_SCROLLBACK_REQ,
        subId,
        0,
        encodeJsonPayload({
          before_line: beforeLine,
          count: clamped,
          ...(typeof epoch === 'number' && epoch > 0 ? { epoch } : {}),
        }),
      )
    },

    sendTermResize(subId: number, payload: TermResizeFrame): boolean {
      if (subId <= 0 || !helloReady) return false
      return sendBinary(FTYPE_TERM_RESIZE, subId, 0, encodeJsonPayload(payload))
    },

    resizeTerm(id: string, cols: number, rows: number): boolean {
      if (!subs.has(id) || !helloReady) return false
      return rawsend({ t: 'resize', id, cols, rows })
    },

    ownBlock(
      _nodeIp: string,
      _name: string,
      _action: 'take' | 'request' | 'disown',
      _dims?: { cols: number; rows: number; pixel_w?: number; pixel_h?: number },
    ): boolean {
      // Removed text frame in v2.1; callers use binary `sendTermResize` or HTTP `/api/v2/blocks/resize`.
      return false
    },

    pauseTerm(id: string): boolean {
      if (!subs.has(id)) return false
      pausedSubs.add(id)
      return helloReady ? rawsend({ t: 'term_pause', id }) : false
    },

    resumeTerm(id: string, sinceSeq?: number): boolean {
      pausedSubs.delete(id)
      const h = subs.get(id)
      if (!h || !helloReady) return false
      const seq =
        typeof sinceSeq === 'number'
          ? Math.max(0, Math.floor(sinceSeq))
          : Math.max(0, Math.floor(h.getSinceSeq?.() ?? 0))
      return rawsend({ t: 'term_resume', id, since_seq: seq })
    },

    sendBinary,

    onBinary(subId: number, handler: BinaryFrameHandler): () => void {
      let set = binaryListeners.get(subId)
      if (!set) {
        set = new Set()
        binaryListeners.set(subId, set)
      }
      set.add(handler)
      return () => {
        const s = binaryListeners.get(subId)
        if (!s) return
        s.delete(handler)
        if (s.size === 0) binaryListeners.delete(subId)
      }
    },

    forceReconnect() {
      backoff = BACKOFF_INITIAL_MS
      consecutiveFailures = 0
      if (reconnectTimer) {
        clearTimeout(reconnectTimer)
        reconnectTimer = null
      }
      if (httpMode()) {
        if (httpSid || httpConnecting || httpTransportOpen) {
          closeHttpTransport()
          connected = false
          helloReady = false
          notifiedControlSubs.clear()
          clearCapsDebounce()
          clearConnectTimeout()
          clearHeartbeat()
          clearActivePromptsOnDisconnect()
        }
      } else if (ws) {
        const old = ws
        ws = null
        connected = false
        helloReady = false
        notifiedControlSubs.clear()
        clearCapsDebounce()
        clearConnectTimeout()
        clearHeartbeat()
        clearActivePromptsOnDisconnect()
        try {
          old.close(4001, 'manual reconnect')
        } catch {
          /* ignore */
        }
      }
      if (subs.size || controlSubs.size || pendingActionReplies.length > 0) {
        connect()
      }
    },

    sub(id: string, node_ip: string, name: string, handlers: KwsHandlers): number {
      handlers.node_ip = node_ip
      handlers.name = name
      subs.set(id, handlers)
      const subId = allocSubNum(id)
      connect()
      if (connected && helloReady && transportOpen()) {
        sendSubFrame(id, handlers)
      }
      return subId
    },

    unsub(id: string) {
      pausedSubs.delete(id)
      if (lastFocusedSubId === id) lastFocusedSubId = null
      if (subs.delete(id) && helloReady) {
        rawsend({ t: 'unsub', id })
      }
      releaseSubNum(id)
      closeIfIdle()
    },

    subControl(id: string, handlers: KwsControlHandlers) {
      const wasEmpty = controlSubs.size === 0
      notifiedControlSubs.delete(id)
      controlSubs.set(id, handlers)
      connect()
      if (connected && helloReady && transportOpen() && wasEmpty) {
        rawsend({
          t: 'request',
          id: `boot_${nextReqNum++}`,
          method: 'session.bootstrap',
          payload: { event_scope: 'all' },
        })
        notifyControlSubUp(id, handlers)
      } else if (connected && helloReady && transportOpen()) {
        notifyControlSubUp(id, handlers)
      }
    },

    unsubControl(id: string) {
      notifiedControlSubs.delete(id)
      controlSubs.delete(id)
      closeIfIdle()
    },
  }

  return api
}

export const kws = makeKws()
