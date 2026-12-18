// Multiplexed WebSocket transport (PROTOCOL_VERSION = 3, strictly backward-compatible with v2).
// Handles RFC 6455 binary frames (12-byte !BBHQ header), hello/welcome reconnect_token + 64-bit
// BigInt apc_nonce, passive any-frame liveness (`lastRxAt`) + visibility-safe heartbeat
// (20s ping / 15s timeout, paused while `document.hidden`, 8s fresh wake probe),
// `term_pause`/`term_resume` flow control, pipelined WS terminal input, and own_block queue.
import { TOKEN } from '@/lib/api'
import { BASE } from '@/lib/base'
import type { WsClientActionFrame, WsClientActionReplyFrame } from '@/lib/contracts.generated'
import {
  FTYPE_TERM_INPUT,
  encodeUtf8,
  packFrame,
  parseNonceBigInt,
  unpackFrame,
  type DecodedBinaryFrame,
} from './binary-wire'
import { isMobileTerminalEnv } from './mobile-display'
import { setTelemetryClientId, trackTelemetry } from '@/lib/telemetry'

export const PROTOCOL_VERSION = 3

export type WsTransportState = 'idle' | 'connecting' | 'ws_open' | 'ws_degraded' | 'offline'
export type WsTransportListener = (state: WsTransportState, reason?: string) => void

const PING_INTERVAL_MS = 20_000
const PONG_TIMEOUT_MS = 15_000
const VISIBILITY_PROBE_TIMEOUT_MS = 8_000
const MOBILE_WAKE_PROBE_TIMEOUT_MS = 2_500
const INITIAL_HANDSHAKE_TIMEOUT_MS = 4_500
const CONNECT_HANDSHAKE_TIMEOUT_MS = 10_000
const WS_DEGRADED_THRESHOLD = 2
const DEGRADED_PROBE_INITIAL_MS = 20_000
const DEGRADED_PROBE_MAX_MS = 120_000
const BACKOFF_INITIAL_MS = 500
const BACKOFF_MAX_MS = 8_000
const CLIENT_CAPS_DEBOUNCE_MS = 50
const ACTION_REPLY_TTL_MS = 30_000
const MAX_PENDING_ACTION_REPLIES = 64

export interface KwsHandlers {
  prime?: (m: any) => void
  hello?: (m: any) => void
  geom?: (m: any) => void
  out?: (m: any) => void
  err?: (m: any) => void
  end?: (m: any) => void
  seq_gap?: (m: any) => void
  term_input_ack?: (m: any) => void
  onBinaryFrame?: (frame: DecodedBinaryFrame) => void
  getSinceSeq?: () => number
  binary?: boolean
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

export interface KwsChatHandlers {
  pane?: string
  offset?: number
  inode?: number
  after_seq?: number
  getCursor?: () => { offset: number; inode: number; after_seq: number }
  chat_event?: (m: any) => void
  chat_delta?: (m: any) => void
  chat_err?: (m: any) => void
  chat_end?: () => void
  _up?: () => void
  _down?: () => void
  node_ip?: string
  name?: string
}

export interface KwsControlHandlers {
  getAfterSeq?: () => number
  onFrame?: (frame: any) => void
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

export interface ClientActionExecResult {
  ok: boolean
  result?: unknown
  error?: string
}

export type ClientActionHandler = (
  frame: WsClientActionFrame,
) => Promise<ClientActionExecResult> | ClientActionExecResult

// Full §6.2 KwsV3Api interface consumed by term-ux-eng and ui-layout-eng
export interface KwsV3Api {
  clientId(): string
  protocolVersion(): number
  pingRttMs(): number | null
  sendControl(frame: Record<string, unknown>): boolean
  announceClientCaps(): boolean
  setClientMetaProvider(provider: () => ClientCapabilitiesMeta): () => void
  setClientActionHandler(handler: ClientActionHandler): () => void
  sendTermInput(
    id: string,
    nodeIp: string,
    name: string,
    data: string,
    opts?: { window?: number; pane?: number; clientSeq?: number },
  ): number
  ownBlock(
    nodeIp: string,
    name: string,
    action: 'take' | 'request' | 'disown',
    dims?: { cols: number; rows: number; pixel_w?: number; pixel_h?: number },
  ): boolean
  pauseTerm(id: string): boolean
  resumeTerm(id: string): boolean
  sendBinary(ftype: number, subId: number, seq: number, payload: Uint8Array): boolean
  onBinary(subId: number, handler: BinaryFrameHandler): () => void
  forceReconnect(): void
}

const CHAT_FRAMES = new Set(['chat_event', 'chat_delta', 'chat_err', 'chat_end'])
const CONTROL_FRAMES = new Set([
  'hello',
  'welcome',
  'session.bootstrap_ok',
  'roster_snapshot',
  'roster_update',
  'projection_update',
  'queue_update',
  'command_receipt',
  'capabilities',
  'activity_update',
  'own_block_update',
  'undo_close_update',
  'ui_prompt',
  'ui_prompt_resolved',
  'layout_sync',
  'open_url',
  'client_action',
])

function toBase64Utf8(text: string): string {
  const bytes = encodeUtf8(text)
  let bin = ''
  const chunk = 0x8000
  for (let i = 0; i < bytes.length; i += chunk) {
    bin += String.fromCharCode(...bytes.subarray(i, i + chunk))
  }
  return btoa(bin)
}

function makeKws() {
  let ws: WebSocket | null = null
  let connected = false
  let transportState: WsTransportState = 'idle'
  let everOpened = false
  let consecutiveHandshakeFailures = 0
  let connectStartedAt = 0
  let openedAt = 0
  let degradedProbeDelay = DEGRADED_PROBE_INITIAL_MS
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

  let negotiatedProto = 2
  let currentClientId = ''
  let reconnectToken = ''
  let currentApcNonce: bigint | null = null
  let serverCaps: Record<string, boolean> = {}
  let nextSubNum = 1
  let nextClientSeq = 1
  let nextBootstrapReqId = 1
  let controlBootstrapped = false
  let controlFallbackTimer: ReturnType<typeof setTimeout> | null = null
  let browserListenersWired = false
  let clientMetaProvider: (() => ClientCapabilitiesMeta) | null = null
  let clientActionHandler: ClientActionHandler | null = null
  let lastSentCapsJson = ''
  let capsDebounceTimer: ReturnType<typeof setTimeout> | null = null
  const pendingActionReplies: Array<{ frame: WsClientActionReplyFrame; expiresAt: number }> = []
  const notifiedControlSubs = new Set<string>()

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
      consecutive_failures: consecutiveHandshakeFailures,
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

  function buildClientMetaPayload(): Record<string, unknown> {
    let meta: ClientCapabilitiesMeta = {}
    if (clientMetaProvider) {
      try {
        meta = clientMetaProvider() || {}
      } catch {
        meta = {}
      }
    }
    const actions = Array.isArray(meta.client_actions) ? meta.client_actions : []
    return {
      kind: meta.kind || 'browser',
      ...(meta.label ? { label: meta.label } : {}),
      client_actions: actions,
      actions,
      ...(meta.active_workspace_id ? { active_workspace_id: meta.active_workspace_id } : {}),
      ...(meta.focused_group_id ? { focused_group_id: meta.focused_group_id } : {}),
    }
  }

  function sendClientCapsIfChanged(): boolean {
    if (!ws || !connected || ws.readyState !== WebSocket.OPEN) return false
    const payload = buildClientMetaPayload()
    const serialized = JSON.stringify(payload)
    if (serialized === lastSentCapsJson) return true
    const ok = rawsend({
      t: 'client_caps',
      ...payload,
    })
    if (ok) {
      lastSentCapsJson = serialized
    }
    return ok
  }

  function scheduleClientCaps(): boolean {
    if (!ws || !connected || ws.readyState !== WebSocket.OPEN) return false
    if (capsDebounceTimer) return true
    capsDebounceTimer = setTimeout(() => {
      capsDebounceTimer = null
      sendClientCapsIfChanged()
    }, CLIENT_CAPS_DEBOUNCE_MS)
    return true
  }

  function enqueueOrSendActionReply(reply: WsClientActionReplyFrame): void {
    if (rawsend(reply)) return
    const now = Date.now()
    for (let i = pendingActionReplies.length - 1; i >= 0; i--) {
      if (
        pendingActionReplies[i].expiresAt <= now ||
        pendingActionReplies[i].frame.call_id === reply.call_id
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
    if (!ws || !connected || ws.readyState !== WebSocket.OPEN) return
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
      /* ignore handler throw */
    }
  }

  function handleIncomingClientAction(frame: WsClientActionFrame) {
    const callId = typeof frame.call_id === 'string' ? frame.call_id.trim() : ''
    if (!callId) return
    let replied = false
    const sendReply = (res: ClientActionExecResult) => {
      if (replied) return
      replied = true
      const ok = Boolean(res?.ok)
      const errText =
        res?.error !== undefined && res.error !== null && String(res.error)
          ? String(res.error)
          : !ok
            ? 'client_action failed'
            : undefined
      const reply: WsClientActionReplyFrame = {
        t: 'client_action_reply',
        call_id: callId,
        ok,
        ...(res?.result !== undefined ? { result: res.result } : {}),
        ...(errText ? { error: errText } : {}),
      }
      enqueueOrSendActionReply(reply)
    }
    const handler = clientActionHandler
    if (!handler) {
      sendReply({ ok: false, error: 'Browser client_action dispatcher not initialized' })
      return
    }
    try {
      Promise.resolve()
        .then(() => handler(frame))
        .then(
          (res) => {
            sendReply(res && typeof res === 'object' ? res : { ok: true, result: res })
          },
          (err) => {
            const msg = err instanceof Error ? err.message : String(err || 'client_action failed')
            sendReply({ ok: false, error: msg })
          },
        )
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err || 'client_action failed')
      sendReply({ ok: false, error: msg })
    }
  }

  const subs = new Map<string, KwsHandlers>()
  const pausedSubs = new Set<string>()
  const idToSubNum = new Map<string, number>()
  const subNumToId = new Map<number, string>()
  const chatSubs = new Map<string, KwsChatHandlers>()
  const controlSubs = new Map<string, KwsControlHandlers>()
  const binaryListeners = new Map<number, Set<BinaryFrameHandler>>()

  function allocSubNum(id: string): number {
    const existing = idToSubNum.get(id)
    if (existing !== undefined) return existing
    for (let tries = 0; tries < 65535; tries++) {
      const candidate = nextSubNum
      nextSubNum = nextSubNum >= 65535 ? 1 : nextSubNum + 1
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

  const wsUrl = () => {
    const params = new URLSearchParams()
    if (TOKEN) params.set('token', TOKEN)
    params.set('proto', String(PROTOCOL_VERSION))
    if (reconnectToken) params.set('reconnect_token', reconnectToken)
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

  // herdr-core style passive any-frame liveness: ANY inbound binary or text frame
  // proves the TCP/WS link is alive and immediately disarms any pending pong watchdog.
  function markFrameReceived() {
    lastRxAt = Date.now()
    if (pongTimeout) {
      clearPongTimeout()
    }
  }

  function sendPing(timeoutMs: number = PONG_TIMEOUT_MS, forceReset = false) {
    if (!ws || !connected || ws.readyState !== WebSocket.OPEN) return
    // Never arm a pong-kill timer while the tab is hidden (Chrome throttles hidden timers to 1/min).
    if (isDocumentHidden()) {
      clearPongTimeout()
      return
    }
    if (forceReset) {
      clearPongTimeout()
    }
    const ts = Date.now()
    lastPingTs = ts
    rawsend({ t: 'ping', ts })
    if (!pongTimeout) {
      const targetSock = ws
      pendingPingSentAt = ts
      pongTimeout = setTimeout(() => {
        pongTimeout = null
        if (ws !== targetSock) return
        // If tab became hidden while timer was pending, never kill the socket on a throttled timer!
        if (isDocumentHidden()) {
          pendingPingSentAt = 0
          return
        }
        // If ANY frame arrived since this probe was sent, the socket is alive.
        if (lastRxAt >= pendingPingSentAt) {
          pendingPingSentAt = 0
          return
        }
        pendingPingSentAt = 0
        // Half-open TCP socket confirmed (zero frames received while visible for timeoutMs)
        trackTelemetry('ws_heartbeat_timeout', { timeout_ms: timeoutMs, rtt_ms: rttMs })
        try {
          targetSock.close(4000, 'ping timeout')
        } catch {
          /* ignore */
        }
        // Force dropped path immediately in case onclose is delayed on dead TCP sockets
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
    // Fast 2.5s wake probe on mobile/touch so dead iOS/cellular zombie sockets reconnect immediately!
    return isMobileTerminalEnv() ? MOBILE_WAKE_PROBE_TIMEOUT_MS : VISIBILITY_PROBE_TIMEOUT_MS
  }

  function probeOrReconnectOnWake(forceFastMobileProbe = false) {
    // ALWAYS clear any stale pongTimeout first so a background-throttled timer can never ambush wake!
    clearPongTimeout()
    if (!subs.size && !chatSubs.size && !controlSubs.size) return
    backoff = BACKOFF_INITIAL_MS
    if (!connected || !ws || ws.readyState !== WebSocket.OPEN) {
      if (reconnectTimer) {
        clearTimeout(reconnectTimer)
        reconnectTimer = null
      }
      // P1-2: Close and clear any hung CONNECTING / CLOSING / CLOSED socket before reconnecting
      // so `connect()` never deadlocks on `if (ws) return`.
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
      for (const [, h] of chatSubs) h._down?.()
      for (const [, ch] of controlSubs) ch._down?.()
    })

    window.addEventListener('online', () => {
      trackTelemetry('net_online')
      consecutiveHandshakeFailures = 0
      degradedProbeDelay = DEGRADED_PROBE_INITIAL_MS
      for (const [, h] of subs) h._online?.()
      backoff = BACKOFF_INITIAL_MS
      if (reconnectTimer) {
        clearTimeout(reconnectTimer)
        reconnectTimer = null
      }
      if (!connected) {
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
        if (subs.size || chatSubs.size || controlSubs.size) connect()
      } else {
        // Probe existing socket immediately after network path switch (Wi-Fi <-> 5G)
        sendPing(wakeProbeTimeoutMs(), true)
      }
    })

    // iOS Safari bfcache wake recovery (`pageshow` with `persisted === true`)
    window.addEventListener('pageshow', (ev) => {
      if (ev.persisted) {
        trackTelemetry('page_show_bfcache')
        probeOrReconnectOnWake(true)
      }
    })

    // Cellular / Wi-Fi handoff detection (Network Information API on Android Chrome / WebView)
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
        // Network path changed (e.g. corporate Wi-Fi -> 5G): re-evaluate WS capability cleanly
        consecutiveHandshakeFailures = 0
        degradedProbeDelay = DEGRADED_PROBE_INITIAL_MS
        probeOrReconnectOnWake(isMobileTerminalEnv())
      })
    } catch {
      /* ignore unsupported navigator.connection */
    }

    if (typeof document !== 'undefined') {
      document.addEventListener('visibilitychange', () => {
        trackTelemetry('page_visibility', { state: document.visibilityState })
        if (document.visibilityState !== 'visible') {
          // Pause pong-kill timeout while tab is hidden
          clearPongTimeout()
          return
        }
        // When WS is already known degraded on this network, avoid blocking UI; let gentle probe schedule
        if (transportState === 'ws_degraded') {
          schedule()
          return
        }
        probeOrReconnectOnWake()
      })
      document.addEventListener('freeze', () => {
        clearPongTimeout()
      })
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

    const direct = binaryListeners.get(frame.subId)
    if (direct) {
      for (const fn of direct) {
        try {
          fn(frame.ftype, frame.seq, frame.payload)
        } catch {
          /* ignore listener throw */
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
    const wantBinary = h.binary !== false
    const subNum = wantBinary ? allocSubNum(id) : 0
    const sinceSeq = Math.max(0, Math.floor(h.getSinceSeq?.() ?? 0))
    rawsend({
      t: 'sub',
      id,
      ...(subNum > 0 ? { sub_num: subNum, binary: true } : {}),
      node_ip: h.node_ip,
      name: h.name,
      window: h.window,
      pane: h.pane,
      since_seq: sinceSeq,
    })
  }

  function clearControlFallback() {
    if (controlFallbackTimer) {
      clearTimeout(controlFallbackTimer)
      controlFallbackTimer = null
    }
  }

  function sendControlSubscribe(useV3Bootstrap: boolean) {
    if (!ws || !connected || controlSubs.size === 0) return
    clearControlFallback()
    let minSeq = 0
    for (const [, ch] of controlSubs) {
      const s = ch.getAfterSeq?.() ?? 0
      if (s > 0 && (minSeq === 0 || s < minSeq)) minSeq = s
    }
    if (useV3Bootstrap) {
      rawsend({
        t: 'session.bootstrap',
        req_id: `bs_${nextBootstrapReqId++}`,
        after_seq: minSeq,
        want_tickets: 8,
      })
    } else {
      rawsend({ t: 'roster_sub', after_seq: minSeq })
    }
    controlBootstrapped = true
  }

  function handleDropped(sock: WebSocket, reason?: string, closeCode?: number) {
    if (ws !== sock) return
    const wasOpen = connected
    const now = Date.now()
    const durationMs = wasOpen && openedAt > 0
      ? now - openedAt
      : connectStartedAt > 0
        ? now - connectStartedAt
        : 0
    ws = null
    connected = false
    controlBootstrapped = false
    notifiedControlSubs.clear()
    clearCapsDebounce()
    lastSentCapsJson = ''
    clearConnectTimeout()
    clearControlFallback()
    clearHeartbeat()
    if (!wasOpen) {
      consecutiveHandshakeFailures += 1
    }
    const offline = typeof navigator !== 'undefined' && navigator.onLine === false
    const why = offline ? 'No internet connection' : reason
    trackTelemetry('ws_close', {
      code: closeCode ?? 0,
      reason: why || '',
      was_open: wasOpen,
      duration_ms: durationMs,
      consecutive_failures: consecutiveHandshakeFailures,
    })
    if (offline) {
      setTransportState('offline', 'navigator_offline')
    } else if (!wasOpen && consecutiveHandshakeFailures >= WS_DEGRADED_THRESHOLD) {
      setTransportState('ws_degraded', why || 'ws_handshake_failed')
    } else if (wasOpen) {
      setTransportState('connecting', why || 'ws_dropped')
    }
    for (const [, h] of subs) h._down?.(why)
    for (const [, h] of chatSubs) h._down?.()
    for (const [, ch] of controlSubs) ch._down?.()
    schedule()
  }

  function connect() {
    wireBrowserNetworkListeners()
    if (ws) return
    if (typeof WebSocket !== 'function') {
      setTransportState('ws_degraded', 'websocket_unsupported')
      return
    }
    if (typeof navigator !== 'undefined' && navigator.onLine === false) {
      setTransportState('offline', 'navigator_offline')
      return
    }
    connectStartedAt = Date.now()
    openedAt = 0
    if (transportState !== 'ws_degraded') {
      setTransportState('connecting')
    }
    trackTelemetry('ws_connect_start', {
      attempt: consecutiveHandshakeFailures + 1,
      ever_opened: everOpened,
      degraded_probe: transportState === 'ws_degraded',
    })
    let sock: WebSocket
    try {
      sock = new WebSocket(wsUrl())
      sock.binaryType = 'arraybuffer'
    } catch (err) {
      consecutiveHandshakeFailures += 1
      trackTelemetry('ws_error', {
        phase: 'construct',
        message: err instanceof Error ? err.message : String(err || 'ws_construct_failed'),
      })
      if (consecutiveHandshakeFailures >= WS_DEGRADED_THRESHOLD) {
        setTransportState('ws_degraded', 'ws_construct_failed')
      }
      schedule()
      return
    }
    ws = sock
    clearConnectTimeout()
    // Fast initial handshake bound (4.5s) when WS has never succeeded in this environment so
    // non-WS WebViews/proxies degrade cleanly; full 10s budget once WS is proven available.
    const handshakeBudgetMs = everOpened ? CONNECT_HANDSHAKE_TIMEOUT_MS : INITIAL_HANDSHAKE_TIMEOUT_MS
    connectTimeout = setTimeout(() => {
      connectTimeout = null
      if (ws !== sock || connected) return
      try {
        sock.close(4000, 'connect timeout')
      } catch {
        /* ignore */
      }
      handleDropped(sock, 'Connection timeout', 4000)
    }, handshakeBudgetMs)

    sock.onopen = () => {
      if (ws !== sock) return
      clearConnectTimeout()
      clearCapsDebounce()
      notifiedControlSubs.clear()
      lastSentCapsJson = ''
      connected = true
      openedAt = Date.now()
      everOpened = true
      consecutiveHandshakeFailures = 0
      degradedProbeDelay = DEGRADED_PROBE_INITIAL_MS
      lastRxAt = openedAt
      backoff = BACKOFF_INITIAL_MS
      setTransportState('ws_open')
      trackTelemetry('ws_open', {
        handshake_ms: connectStartedAt > 0 ? openedAt - connectStartedAt : 0,
        reconnect: Boolean(reconnectToken),
      })
      startHeartbeat()

      // Negotiate v3 capabilities immediately (v2 servers safely ignore unknown frame types)
      const helloMeta = buildClientMetaPayload()
      const sentHello = rawsend({
        t: 'client_hello',
        protocol_version: PROTOCOL_VERSION,
        reconnect_token: reconnectToken || undefined,
        client_id: currentClientId || undefined,
        binary: true,
        zlib: false,
        ...helloMeta,
      })
      if (sentHello) {
        lastSentCapsJson = JSON.stringify(helloMeta)
      }
      flushPendingActionReplies()

      for (const [id, h] of subs) {
        sendSubFrame(id, h)
        if (pausedSubs.has(id)) {
          const subNum = idToSubNum.get(id) ?? 0
          rawsend({ t: 'term_pause', id, ...(subNum > 0 ? { sub_num: subNum } : {}) })
        }
        h._up?.()
      }
      for (const [id, h] of chatSubs) {
        const cur = h.getCursor?.()
        rawsend({
          t: 'chat_sub',
          id,
          node_ip: h.node_ip,
          name: h.name,
          pane: h.pane,
          offset: cur?.offset ?? h.offset ?? 0,
          inode: cur?.inode ?? h.inode ?? 0,
          after_seq: cur?.after_seq ?? h.after_seq ?? 0,
        })
        h._up?.()
      }
      if (controlSubs.size > 0) {
        controlBootstrapped = false
        clearControlFallback()
        // Wait briefly for server `hello` (sent immediately on upgrade) so v3 servers receive
        // 1-RTT `session.bootstrap` while legacy v2 servers fall back to `roster_sub`.
        controlFallbackTimer = setTimeout(() => {
          controlFallbackTimer = null
          if (ws === sock && connected && !controlBootstrapped && controlSubs.size > 0) {
            sendControlSubscribe(negotiatedProto >= 3)
            for (const [id, ch] of controlSubs) notifyControlSubUp(id, ch)
          }
        }, 200)
      }
    }

    sock.onmessage = (ev) => {
      if (ws !== sock) return
      // Passive any-frame liveness: ANY incoming binary or text frame proves link liveness!
      markFrameReceived()

      // Binary WS data plane (RFC 6455 Opcode 0x02)
      if (ev.data instanceof ArrayBuffer) {
        dispatchBinaryFrame(ev.data)
        return
      }
      if (typeof Blob !== 'undefined' && ev.data instanceof Blob) {
        void ev.data.arrayBuffer().then(dispatchBinaryFrame).catch(() => {})
        return
      }

      let m: any
      try {
        m = JSON.parse(ev.data)
      } catch {
        return
      }
      if (!m || typeof m !== 'object') return

      // Application-level heartbeat reply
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

      // Server handshake metadata (v2 or v3 hello / v3 welcome)
      if ((m.t === 'hello' || m.t === 'welcome') && typeof m.id !== 'string') {
        if (typeof m.protocol_version === 'number') negotiatedProto = m.protocol_version
        if (typeof m.client_id === 'string' && m.client_id) {
          currentClientId = m.client_id
          setTelemetryClientId(currentClientId)
        }
        if (typeof m.reconnect_token === 'string' && m.reconnect_token) {
          reconnectToken = m.reconnect_token
        }
        if (m.apc_nonce !== undefined && m.apc_nonce !== null) {
          const parsed = parseNonceBigInt(m.apc_nonce)
          if (parsed !== null) currentApcNonce = parsed
        }
        if (m.server_capabilities && typeof m.server_capabilities === 'object') {
          serverCaps = { ...serverCaps, ...m.server_capabilities }
        }
        if (m.t === 'welcome' && typeof m.binary === 'boolean') {
          serverCaps.binary_frames = m.binary
        }
        flushPendingActionReplies()
        if (m.t === 'hello') {
          sendClientCapsIfChanged()
          if (controlSubs.size > 0 && !controlBootstrapped) {
            sendControlSubscribe(negotiatedProto >= 3)
            for (const [id, ch] of controlSubs) notifyControlSubUp(id, ch)
          }
        }
      }

      if (m.t === 'client_action' && typeof m.id !== 'string') {
        const targetId = typeof m.target_client_id === 'string' ? m.target_client_id.trim() : ''
        // Never treat an unset `currentClientId` as a wildcard matching an explicit `target_client_id`!
        if (!targetId || (Boolean(currentClientId) && targetId === currentClientId)) {
          handleIncomingClientAction(m as WsClientActionFrame)
        }
      }

      if (CONTROL_FRAMES.has(m.t) && typeof m.id !== 'string') {
        for (const [, ch] of controlSubs) {
          try {
            ch.onFrame?.(m)
          } catch {
            /* ignore handler throw */
          }
        }
        return
      }

      if (typeof m.id !== 'string') return
      if (CHAT_FRAMES.has(m.t)) {
        const ch = chatSubs.get(m.id)
        const fn = ch && (ch as any)[m.t]
        if (typeof fn === 'function') {
          try {
            fn(m)
          } catch {
            /* ignore handler throw */
          }
        }
        return
      }

      const h = subs.get(m.id)
      const fn = h && (h as any)[m.t]
      if (typeof fn === 'function') {
        try {
          fn(m)
        } catch {
          /* ignore handler throw */
        }
      }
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
      (!subs.size && !chatSubs.size && !controlSubs.size && pendingActionReplies.length === 0)
    ) {
      return
    }
    if (typeof WebSocket !== 'function') return
    if (typeof navigator !== 'undefined' && navigator.onLine === false) return
    if (transportState === 'ws_degraded') {
      // Non-destructive low-frequency background WS probe (paused while hidden/offline).
      // Active SSE panes stay undisturbed until a probe actually opens WS cleanly.
      if (isDocumentHidden()) return
      const delay = degradedProbeDelay + Math.floor(Math.random() * 1_000)
      degradedProbeDelay = Math.min(degradedProbeDelay * 2, DEGRADED_PROBE_MAX_MS)
      reconnectTimer = setTimeout(() => {
        reconnectTimer = null
        if (isDocumentHidden()) return
        connect()
      }, delay)
      return
    }
    const jitter = Math.floor(Math.random() * 150)
    reconnectTimer = setTimeout(() => {
      reconnectTimer = null
      connect()
    }, backoff + jitter)
    backoff = Math.min(backoff * 2, BACKOFF_MAX_MS)
  }

  function closeIfIdle() {
    if (subs.size || chatSubs.size || controlSubs.size || pendingActionReplies.length > 0) return
    clearConnectTimeout()
    clearCapsDebounce()
    clearHeartbeat()
    notifiedControlSubs.clear()
    lastSentCapsJson = ''
    if (reconnectTimer) {
      clearTimeout(reconnectTimer)
      reconnectTimer = null
    }
    if (ws) {
      const sock = ws
      ws = null
      connected = false
      try {
        sock.close(1000, 'idle')
      } catch {
        /* ignore */
      }
    }
  }

  function rawsend(obj: unknown): boolean {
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
    if (ws && connected && ws.readyState === WebSocket.OPEN) {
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

  const api: KwsV3Api & {
    connected(): boolean
    transportState(): WsTransportState
    onTransportChange(fn: WsTransportListener): () => void
    apcNonce(): bigint | null
    isOnline(): boolean
    hasServerCap(cap: string): boolean
    subNumFor(id: string): number
    sub(id: string, node_ip: string, name: string, handlers: KwsHandlers): number
    unsub(id: string): void
    subChat(id: string, nodeIp: string, name: string, handlers: KwsChatHandlers): void
    unsubChat(id: string): void
    subControl(id: string, handlers: KwsControlHandlers): void
    unsubControl(id: string): void
  } = {
    connected: () => connected,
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
    apcNonce: () => currentApcNonce,
    isOnline: () => (typeof navigator === 'undefined' ? true : navigator.onLine !== false),
    hasServerCap: (cap: string) => Boolean(serverCaps[cap]),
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

    sendTermInput(
      id: string,
      nodeIp: string,
      name: string,
      data: string,
      opts?: { window?: number; pane?: number; clientSeq?: number },
    ): number {
      const clientSeq = opts?.clientSeq && opts.clientSeq > 0 ? opts.clientSeq : nextClientSeq++
      if (!ws || !connected || ws.readyState !== WebSocket.OPEN) return 0

      const subNum = idToSubNum.get(id) ?? 0
      // Prefer zero-overhead binary TERM_INPUT (0x03) when v3 binary frames are negotiated
      if (negotiatedProto >= 3 && serverCaps.binary_frames && subNum > 0) {
        const ok = sendBinary(FTYPE_TERM_INPUT, subNum, clientSeq, encodeUtf8(data))
        return ok ? clientSeq : 0
      }

      // Otherwise use v3 JSON term_input (still pipelined over WS with client_seq dedup)
      if (negotiatedProto >= 3 || serverCaps.ws_term_input) {
        const ok = rawsend({
          t: 'term_input',
          id,
          ...(subNum > 0 ? { sub_num: subNum } : {}),
          node_ip: nodeIp,
          name,
          client_seq: clientSeq,
          data_b64: toBase64Utf8(data),
          window: opts?.window ?? null,
          pane: opts?.pane ?? null,
        })
        return ok ? clientSeq : 0
      }

      return 0
    },

    ownBlock(
      nodeIp: string,
      name: string,
      action: 'take' | 'request' | 'disown',
      dims?: { cols: number; rows: number; pixel_w?: number; pixel_h?: number },
    ): boolean {
      return rawsend({
        t: 'own_block',
        node_ip: nodeIp,
        name,
        action,
        ...(dims
          ? {
              cols: dims.cols,
              rows: dims.rows,
              ...(dims.pixel_w ? { pixel_w: dims.pixel_w } : {}),
              ...(dims.pixel_h ? { pixel_h: dims.pixel_h } : {}),
            }
          : {}),
      })
    },

    pauseTerm(id: string): boolean {
      if (!subs.has(id)) return false
      pausedSubs.add(id)
      const subNum = idToSubNum.get(id) ?? 0
      return rawsend({
        t: 'term_pause',
        id,
        ...(subNum > 0 ? { sub_num: subNum } : {}),
      })
    },

    resumeTerm(id: string): boolean {
      pausedSubs.delete(id)
      if (!subs.has(id)) return false
      const subNum = idToSubNum.get(id) ?? 0
      return rawsend({
        t: 'term_resume',
        id,
        ...(subNum > 0 ? { sub_num: subNum } : {}),
      })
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
      consecutiveHandshakeFailures = 0
      degradedProbeDelay = DEGRADED_PROBE_INITIAL_MS
      if (reconnectTimer) {
        clearTimeout(reconnectTimer)
        reconnectTimer = null
      }
      if (ws) {
        const old = ws
        ws = null
        connected = false
        controlBootstrapped = false
        notifiedControlSubs.clear()
        clearCapsDebounce()
        lastSentCapsJson = ''
        clearConnectTimeout()
        clearHeartbeat()
        try {
          old.close(4001, 'manual reconnect')
        } catch {
          /* ignore */
        }
      }
      if (subs.size || chatSubs.size || controlSubs.size || pendingActionReplies.length > 0) {
        connect()
      }
    },

    sub(id: string, node_ip: string, name: string, handlers: KwsHandlers): number {
      handlers.node_ip = node_ip
      handlers.name = name
      subs.set(id, handlers)
      const subNum = handlers.binary !== false ? allocSubNum(id) : 0
      connect()
      if (connected) {
        sendSubFrame(id, handlers)
      }
      return subNum
    },

    unsub(id: string) {
      const subNum = idToSubNum.get(id)
      pausedSubs.delete(id)
      if (subs.delete(id)) {
        rawsend({ t: 'unsub', id, ...(subNum ? { sub_num: subNum } : {}) })
      }
      releaseSubNum(id)
      closeIfIdle()
    },

    subChat(id: string, nodeIp: string, name: string, handlers: KwsChatHandlers) {
      handlers.node_ip = nodeIp
      handlers.name = name
      chatSubs.set(id, handlers)
      connect()
      const cur = handlers.getCursor?.()
      rawsend({
        t: 'chat_sub',
        id,
        node_ip: nodeIp,
        name,
        pane: handlers.pane,
        offset: cur?.offset ?? handlers.offset ?? 0,
        inode: cur?.inode ?? handlers.inode ?? 0,
        after_seq: cur?.after_seq ?? handlers.after_seq ?? 0,
      })
    },

    unsubChat(id: string) {
      if (chatSubs.delete(id)) rawsend({ t: 'chat_unsub', id })
      closeIfIdle()
    },

    subControl(id: string, handlers: KwsControlHandlers) {
      const wasEmpty = controlSubs.size === 0
      notifiedControlSubs.delete(id)
      controlSubs.set(id, handlers)
      connect()
      if (connected && wasEmpty) {
        sendControlSubscribe(negotiatedProto >= 3)
        notifyControlSubUp(id, handlers)
      } else if (connected && controlBootstrapped) {
        notifyControlSubUp(id, handlers)
      }
    },

    unsubControl(id: string) {
      notifiedControlSubs.delete(id)
      if (controlSubs.delete(id) && controlSubs.size === 0) {
        rawsend({ t: 'roster_unsub' })
      }
      closeIfIdle()
    },
  }

  return api
}

export const kws = makeKws()
