// Native Kore v2.1 WebSocket Transport (`kore.control.v2`).
// Implements v2.1 hello/welcome handshake, reconnect token + last_seq resume,
// boot_id change detection, gapless event stream with snapshot hold-back,
// multiplexed RPC request/response, and at-most-once TERM_INPUT ACK / in_flight handling.

import { EventStreamTracker, type SnapshotScope, type WelcomeOutcome } from './eventStream.ts'
import {
  API_MIN_REVISION,
  API_REVISION,
  type ControlHello,
  type ControlWelcome,
  type EventFrame,
  type RequestFrame,
  type ResponseFrame,
  type RpcError,
  type TermInputAckFrame,
  validateInstanceId,
} from './protocol.ts'
import type { WsConnState } from './types.ts'
import { normalizeBaseUrl } from './utils.ts'
import {
  type DecodedFrame,
  FTYPE_PING,
  FTYPE_TERM_INPUT,
  FTYPE_TERM_RESIZE,
  FTYPE_TERM_SCROLLBACK_REQ,
  encodeJsonPayload,
  packFrame,
  unpackFrame,
} from './wire.ts'

export class RpcClientError extends Error {
  readonly code: string
  readonly status?: number
  readonly details?: unknown

  constructor(err: RpcError) {
    super(err.message || err.code || 'RPC error')
    this.name = 'RpcClientError'
    this.code = err.code || 'internal'
    this.status = err.status
    this.details = err.details
  }
}

export interface TermSubHandlers {
  getSinceSeq: () => number
  onFrame: (f: DecodedFrame) => void
  onInputAck?: (clientSeq: number, ack: { ok: boolean; deduped: boolean; error?: string }) => void
  onInputInFlight?: (clientSeq: number) => void
  onGeom?: (cols: number, rows: number) => void
  onError?: (err: string) => void
  onDisconnect?: () => void
  /** Called right after v2.1 `welcome` completes and BEFORE `sub` is sent on open/reconnect. */
  onHelloReady?: (restarted: boolean) => void
  onReconnect?: (restarted: boolean) => void
}

interface SubRecord {
  id: string
  subId: number
  node_ip: string
  name: string
  block_id?: string
  handlers: TermSubHandlers
}

interface PendingRequest {
  id: string
  method: string
  snapshotId: number | null
  resolveScopes?: (payload: unknown) => SnapshotScope[]
  resolve: (res: { payload: unknown; seq: number }) => void
  reject: (err: Error) => void
  timer: ReturnType<typeof setTimeout>
}

type StatusListener = (st: WsConnState, rttMs: number | null) => void
type ControlListener = (msg: Record<string, unknown>) => void
type WelcomeListener = (welcome: ControlWelcome, outcome: WelcomeOutcome) => void
type EventListener = (frame: EventFrame, gapDetected: boolean) => void

const PING_INTERVAL_MS = 15_000
const WATCHDOG_TIMEOUT_MS = 45_000
const MAX_BACKOFF_MS = 10_000
const DEFAULT_RPC_TIMEOUT_MS = 15_000

function generateInstanceId(): string {
  const rand =
    typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function'
      ? crypto.randomUUID().replace(/-/g, '').slice(0, 16)
      : Math.random().toString(36).slice(2, 16)
  return `web_${rand}`
}

/**
 * Build a strictly valid v2.1 `ControlHello` frame (matches `#[serde(deny_unknown_fields)]`).
 */
export function buildControlHello(opts: {
  instanceId: string
  reconnectToken?: string | null
  lastSeq?: number
  label?: string
  version?: string
  features?: string[]
}): ControlHello {
  const instanceId = validateInstanceId(opts.instanceId) ? opts.instanceId : generateInstanceId()
  const hello: ControlHello = {
    t: 'hello',
    api_revision: API_REVISION,
    api_min_revision: API_MIN_REVISION,
    client: {
      kind: 'app',
      platform: 'web',
      name: 'kore-web',
      version: opts.version ?? '2.1.0',
      label: opts.label ?? 'Kore Web',
      instance_id: instanceId,
    },
  }
  if (opts.reconnectToken) {
    hello.reconnect_token = opts.reconnectToken
    if (typeof opts.lastSeq === 'number' && opts.lastSeq > 0) {
      hello.last_seq = Math.floor(opts.lastSeq)
    }
  }
  if (opts.features && opts.features.length > 0) {
    hello.features = opts.features
  }
  return hello
}

export function resolveWsUrl(
  baseUrl: string,
  token: string,
  relay?: { relayUrl?: string; hostId?: string },
): string {
  const qs = token.trim() ? `?token=${encodeURIComponent(token.trim())}` : ''
  const relayUrl = (relay?.relayUrl || '').trim()
  const hostId = (relay?.hostId || '').trim()
  if (relayUrl && hostId) {
    const withScheme = /^(?:wss?|https?):\/\//i.test(relayUrl) ? relayUrl : `wss://${relayUrl}`
    const wsBase = withScheme
      .replace(/^https:/i, 'wss:')
      .replace(/^http:/i, 'ws:')
      .replace(/\/ws(?:\/.*)?$/i, '')
      .replace(/\/+$/, '')
    return `${wsBase}/ws/client/${encodeURIComponent(hostId)}${qs}`
  }
  const wsBase = normalizeBaseUrl(baseUrl).replace(/^https:/i, 'wss:').replace(/^http:/i, 'ws:')
  return `${wsBase}/ws${qs}`
}

export class KoreWsClient {
  private ws: WebSocket | null = null
  private wsUrl = ''
  private connState: WsConnState = 'idle'
  private lastRttMs: number | null = null
  private lastRxAt = 0
  private attempt = 0
  private hasOpenedOnce = false
  private intentionalClose = false
  private reconnectTimer: ReturnType<typeof setTimeout> | null = null
  private pingTimer: ReturnType<typeof setInterval> | null = null

  private statusListeners = new Set<StatusListener>()
  private controlListeners = new Set<ControlListener>()
  private welcomeListeners = new Set<WelcomeListener>()
  private eventListeners = new Set<EventListener>()

  private subsById = new Map<string, SubRecord>()
  private subIdToKey = new Map<number, string>()
  private nextSubId = 1
  private focusedId: string | null = null

  private readonly tracker = new EventStreamTracker()
  private readonly instanceId = generateInstanceId()
  private welcomeReady = false
  private lastWelcome: ControlWelcome | null = null
  private nextReqId = 1
  private pendingRequests = new Map<string, PendingRequest>()
  private welcomeWaiters: Array<{ resolve: () => void; reject: (err: Error) => void }> = []

  constructor() {
    if (typeof window === 'undefined') return
    const wake = () => {
      if (this.intentionalClose || !this.wsUrl) return
      if (this.connState === 'open' && this.ws && this.ws.readyState === WebSocket.OPEN) {
        // Mobile browsers freeze sockets in the background without firing `close`.
        // On foreground/online, reconnect immediately if the watchdog window elapsed,
        // otherwise probe liveness with an immediate ping.
        if (Date.now() - this.lastRxAt > WATCHDOG_TIMEOUT_MS) {
          try {
            this.ws.close()
          } catch {
            /* ignore */
          }
          return
        }
        this.sendBinaryPing()
        return
      }
      if (this.connState !== 'connecting') {
        this.attempt = 0
        this.connectNow()
      }
    }
    window.addEventListener('online', wake)
    window.addEventListener('offline', () => {
      if (this.connState !== 'idle') this.setStatus('offline')
    })
    document.addEventListener('visibilitychange', () => {
      if (document.visibilityState === 'visible') wake()
    })
  }

  private buildWsUrl(
    baseUrl: string,
    token: string,
    relay?: { relayUrl?: string; hostId?: string },
  ): string {
    return resolveWsUrl(baseUrl, token, relay)
  }

  private setStatus(next: WsConnState): void {
    if (this.connState === next) return
    this.connState = next
    this.emitStatus()
  }

  private emitStatus(): void {
    for (const fn of this.statusListeners) {
      try {
        fn(this.connState, this.lastRttMs)
      } catch {
        /* ignore */
      }
    }
  }

  private clearTimers(): void {
    if (this.reconnectTimer !== null) {
      clearTimeout(this.reconnectTimer)
      this.reconnectTimer = null
    }
    if (this.pingTimer !== null) {
      clearInterval(this.pingTimer)
      this.pingTimer = null
    }
  }

  private allocSubId(): number {
    for (let i = 0; i < 65534; i++) {
      const cand = this.nextSubId
      this.nextSubId = this.nextSubId >= 65534 ? 1 : this.nextSubId + 1
      if (!this.subIdToKey.has(cand)) return cand
    }
    return 1
  }

  private rejectPendingRequests(reason: string): void {
    const err = new Error(reason)
    for (const req of this.pendingRequests.values()) {
      clearTimeout(req.timer)
      if (req.snapshotId !== null) this.tracker.failSnapshot(req.snapshotId)
      req.reject(err)
    }
    this.pendingRequests.clear()
  }

  private flushWelcomeWaiters(err?: Error): void {
    const list = this.welcomeWaiters
    this.welcomeWaiters = []
    for (const w of list) {
      if (err) w.reject(err)
      else w.resolve()
    }
  }

  configure(baseUrl: string, token: string, relay?: { relayUrl?: string; hostId?: string }): void {
    const nextUrl = this.buildWsUrl(baseUrl, token, relay)
    this.intentionalClose = false
    if (
      nextUrl === this.wsUrl &&
      this.ws &&
      (this.ws.readyState === WebSocket.OPEN || this.ws.readyState === WebSocket.CONNECTING)
    ) {
      return
    }
    this.wsUrl = nextUrl
    this.attempt = 0
    this.hasOpenedOnce = false
    this.welcomeReady = false
    this.lastWelcome = null
    this.tracker.resetAll()
    this.rejectPendingRequests('WebSocket reconfigured')
    this.closeSocketOnly()
    this.connectNow()
  }

  disconnect(): void {
    this.intentionalClose = true
    this.wsUrl = ''
    this.welcomeReady = false
    this.lastWelcome = null
    this.tracker.resetAll()
    this.rejectPendingRequests('WebSocket disconnected')
    this.flushWelcomeWaiters(new Error('WebSocket disconnected'))
    this.closeSocketOnly()
    this.lastRttMs = null
    this.setStatus('idle')
  }

  private closeSocketOnly(): void {
    this.clearTimers()
    this.welcomeReady = false
    if (!this.ws) return
    const sock = this.ws
    this.ws = null
    sock.onopen = sock.onmessage = sock.onerror = sock.onclose = null
    try {
      sock.close()
    } catch {
      /* ignore */
    }
  }

  private connectNow(): void {
    if (!this.wsUrl || this.intentionalClose) return
    this.closeSocketOnly()
    const offline = typeof navigator !== 'undefined' && navigator.onLine === false
    this.setStatus(offline ? 'offline' : this.hasOpenedOnce ? 'reconnecting' : 'connecting')

    let sock: WebSocket
    try {
      sock = new WebSocket(this.wsUrl)
    } catch {
      this.scheduleReconnect()
      return
    }
    sock.binaryType = 'arraybuffer'
    this.ws = sock

    sock.onopen = () => {
      if (this.ws !== sock) return
      this.hasOpenedOnce = true
      this.attempt = 0
      this.lastRxAt = Date.now()
      this.setStatus('open')
      this.startHeartbeat()

      this.welcomeReady = false
      const hello = buildControlHello({
        instanceId: this.instanceId,
        reconnectToken: this.tracker.getReconnectToken(),
        lastSeq: this.tracker.getLastSeq(),
      })
      this.sendJson(hello as unknown as Record<string, unknown>)
      this.sendBinaryPing()
    }

    sock.onmessage = (ev) => {
      if (this.ws !== sock) return
      this.lastRxAt = Date.now()
      if (typeof ev.data === 'string') this.handleText(ev.data)
      else if (ev.data instanceof ArrayBuffer) this.handleBinary(ev.data)
      else if (ev.data instanceof Blob) {
        ev.data
          .arrayBuffer()
          .then((b) => this.handleBinary(b))
          .catch(() => undefined)
      }
    }

    sock.onclose = () => {
      if (this.ws !== sock) return
      this.ws = null
      this.welcomeReady = false
      this.clearTimers()
      this.rejectPendingRequests('WebSocket connection closed')
      for (const sub of this.subsById.values()) {
        try {
          sub.handlers.onDisconnect?.()
        } catch {
          /* ignore */
        }
      }
      if (!this.intentionalClose) this.scheduleReconnect()
    }
  }

  private scheduleReconnect(): void {
    if (this.intentionalClose || !this.wsUrl) return
    this.setStatus(typeof navigator !== 'undefined' && navigator.onLine === false ? 'offline' : 'reconnecting')
    const base = Math.min(MAX_BACKOFF_MS, 500 * Math.pow(2, Math.min(this.attempt, 5)))
    const delay = Math.round(base * (0.85 + Math.random() * 0.3))
    this.attempt += 1
    this.reconnectTimer = setTimeout(() => {
      this.reconnectTimer = null
      this.connectNow()
    }, delay)
  }

  private startHeartbeat(): void {
    if (this.pingTimer !== null) clearInterval(this.pingTimer)
    this.pingTimer = setInterval(() => {
      if (!this.ws || this.ws.readyState !== WebSocket.OPEN) return
      if (Date.now() - this.lastRxAt > WATCHDOG_TIMEOUT_MS) {
        try {
          this.ws.close()
        } catch {
          /* ignore */
        }
        return
      }
      this.sendBinaryPing()
    }, PING_INTERVAL_MS)
  }

  private sendBinaryPing(): void {
    const body = new Uint8Array(8)
    new DataView(body.buffer).setBigUint64(0, BigInt(Date.now()), false)
    this.sendBinary(packFrame(FTYPE_PING, 0, 0, body))
  }

  private updateRtt(sentMs: number): void {
    const rtt = Math.max(0, Math.min(60_000, Date.now() - sentMs))
    if (this.lastRttMs !== rtt) {
      this.lastRttMs = rtt
      this.emitStatus()
    }
  }

  private handleBinary(buf: ArrayBuffer): void {
    const frame = unpackFrame(buf)
    if (!frame) return
    if (frame.ftype === FTYPE_PING) {
      if (frame.payload.byteLength >= 8) {
        const dv = new DataView(frame.payload.buffer, frame.payload.byteOffset, frame.payload.byteLength)
        this.updateRtt(Number(dv.getBigUint64(0, false)))
      }
      return
    }
    const key = this.subIdToKey.get(frame.subId)
    const sub = key ? this.subsById.get(key) : undefined
    if (sub) {
      try {
        sub.handlers.onFrame(frame)
      } catch {
        /* ignore */
      }
    }
  }

  private dispatchEvents(frames: EventFrame[], gapDetected = false): void {
    for (const frame of frames) {
      for (const fn of this.eventListeners) {
        try {
          fn(frame, gapDetected)
        } catch {
          /* ignore */
        }
      }
    }
  }

  private handleText(raw: string): void {
    let msg: Record<string, unknown>
    try {
      const parsed = JSON.parse(raw)
      if (!parsed || typeof parsed !== 'object') return
      msg = parsed as Record<string, unknown>
    } catch {
      return
    }

    const t = typeof msg.t === 'string' ? msg.t : ''

    if (t === 'welcome') {
      const welcome = msg as unknown as ControlWelcome
      if (!welcome.client || typeof welcome.client.id !== 'string') return
      const outcome = this.tracker.applyWelcome(welcome)
      this.lastWelcome = welcome
      this.welcomeReady = true
      this.flushWelcomeWaiters()

      // Notify terminal subscriptions right after welcome and BEFORE sending `sub`
      const restarted = outcome.bootChanged
      for (const sub of this.subsById.values()) {
        try {
          sub.handlers.onHelloReady?.(restarted)
        } catch {
          /* ignore */
        }
        this.sendSub(sub)
        try {
          sub.handlers.onReconnect?.(restarted)
        } catch {
          /* ignore */
        }
      }
      if (this.focusedId && this.subsById.has(this.focusedId)) {
        this.sendJson({ t: 'focus', id: this.focusedId })
      }
      for (const fn of this.welcomeListeners) {
        try {
          fn(welcome, outcome)
        } catch {
          /* ignore */
        }
      }
    } else if (t === 'response') {
      const resp = msg as unknown as ResponseFrame
      const pending = this.pendingRequests.get(resp.id)
      if (pending) {
        this.pendingRequests.delete(resp.id)
        clearTimeout(pending.timer)
        if (resp.error) {
          const released = pending.snapshotId !== null ? this.tracker.failSnapshot(pending.snapshotId) : []
          pending.reject(new RpcClientError(resp.error))
          if (released.length > 0) this.dispatchEvents(released)
        } else {
          const responseSeq = typeof resp.seq === 'number' ? resp.seq : 0
          const appliedScopes = pending.resolveScopes ? pending.resolveScopes(resp.payload) : undefined
          pending.resolve({ payload: resp.payload, seq: responseSeq })
          // Release held events strictly AFTER resolving the snapshot promise (microtask)
          // so the caller applies the snapshot before any seq > response.seq events run!
          if (pending.snapshotId !== null) {
            const snapId = pending.snapshotId
            queueMicrotask(() => {
              const replay = this.tracker.completeSnapshot(snapId, responseSeq, appliedScopes)
              if (replay.length > 0) this.dispatchEvents(replay)
            })
          }
        }
      }
    } else if (t === 'event') {
      const ev = msg as unknown as EventFrame
      const res = this.tracker.ingestEvent(ev)
      if (res.dispatch.length > 0) {
        this.dispatchEvents(res.dispatch, res.gapDetected)
      }
    } else if (t === 'pong' && typeof msg.ts === 'number') {
      this.updateRtt(msg.ts)
    } else if (t === 'term_input_ack') {
      const ack = msg as unknown as TermInputAckFrame
      const sub = this.resolveSub(msg)
      if (sub && typeof ack.client_seq === 'number') {
        const ok = ack.ok !== false
        const error = typeof ack.error === 'string' ? ack.error : undefined
        if (!ok && error === 'in_flight') {
          sub.handlers.onInputInFlight?.(ack.client_seq)
        } else {
          sub.handlers.onInputAck?.(ack.client_seq, {
            ok,
            deduped: ack.deduped === true,
            error,
          })
        }
      }
    } else if (t === 'geom') {
      const sub = this.resolveSub(msg)
      if (sub && typeof msg.cols === 'number' && typeof msg.rows === 'number') {
        sub.handlers.onGeom?.(msg.cols, msg.rows)
      }
    } else if (t === 'err') {
      const sub = this.resolveSub(msg)
      // Never fail a terminal controller on a control error that names no pane.
      if (sub) sub.handlers.onError?.(String(msg.error ?? 'WebSocket error'))
    }

    for (const fn of this.controlListeners) {
      try {
        fn(msg)
      } catch {
        /* ignore */
      }
    }
  }

  private resolveSub(msg: Record<string, unknown>): SubRecord | undefined {
    if (typeof msg.id === 'string' && msg.id) {
      const direct = this.subsById.get(msg.id)
      if (direct) return direct
    }
    if (typeof msg.sub_id === 'number') {
      const key = this.subIdToKey.get(msg.sub_id)
      if (key) return this.subsById.get(key)
    }
    return undefined
  }

  private sendSub(sub: SubRecord): void {
    const body: Record<string, unknown> = {
      t: 'sub',
      id: sub.id,
      sub_id: sub.subId,
      since_seq: Math.max(0, Math.floor(sub.handlers.getSinceSeq() || 0)),
      want_scrollback: false,
    }
    if (sub.block_id) body.block_id = sub.block_id
    if (sub.node_ip) body.node_ip = sub.node_ip
    if (sub.name) body.name = sub.name
    this.sendJson(body)
  }

  private sendBinary(bytes: Uint8Array<ArrayBuffer>): boolean {
    if (!this.ws || this.ws.readyState !== WebSocket.OPEN) return false
    try {
      this.ws.send(bytes)
      return true
    } catch {
      return false
    }
  }

  state(): WsConnState {
    return this.connState
  }

  rttMs(): number | null {
    return this.lastRttMs
  }

  isWelcomeReady(): boolean {
    return this.welcomeReady
  }

  welcomeInfo(): ControlWelcome | null {
    return this.lastWelcome
  }

  lastSeq(): number {
    return this.tracker.getLastSeq()
  }

  waitUntilReady(timeoutMs = 10_000): Promise<void> {
    if (this.welcomeReady && this.ws?.readyState === WebSocket.OPEN) return Promise.resolve()
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.welcomeWaiters = this.welcomeWaiters.filter((w) => w !== waiter)
        reject(new Error('Timed out waiting for v2.1 welcome'))
      }, timeoutMs)
      const waiter = {
        resolve: () => {
          clearTimeout(timer)
          resolve()
        },
        reject: (err: Error) => {
          clearTimeout(timer)
          reject(err)
        },
      }
      this.welcomeWaiters.push(waiter)
    })
  }

  /**
   * Send a v2.1 control RPC `request` frame and await its matching `response` frame.
   * When `snapshotScopes` is provided, activates snapshot hold-back before sending
   * and suppresses stale events (`seq <= response.seq`) atomically on completion.
   */
  async request<T = unknown>(
    method: string,
    payload?: unknown,
    opts?: {
      timeoutMs?: number
      snapshotScopes?: SnapshotScope[]
      resolveScopes?: (payload: T) => SnapshotScope[]
    },
  ): Promise<{ payload: T; seq: number }> {
    if (!this.welcomeReady) {
      await this.waitUntilReady(Math.min(opts?.timeoutMs ?? DEFAULT_RPC_TIMEOUT_MS, 8_000))
    }
    if (!this.ws || this.ws.readyState !== WebSocket.OPEN) {
      throw new Error('WebSocket is not open')
    }

    const id = String(this.nextReqId++)
    const snapshotId = opts?.snapshotScopes ? this.tracker.beginSnapshot(opts.snapshotScopes) : null
    const frame: RequestFrame =
      payload !== undefined ? { t: 'request', id, method, payload } : { t: 'request', id, method }

    return new Promise<{ payload: T; seq: number }>((resolve, reject) => {
      const timer = setTimeout(() => {
        const entry = this.pendingRequests.get(id)
        if (!entry) return
        this.pendingRequests.delete(id)
        if (entry.snapshotId !== null) {
          const released = this.tracker.failSnapshot(entry.snapshotId)
          if (released.length > 0) this.dispatchEvents(released)
        }
        reject(new Error(`RPC ${method} timed out`))
      }, opts?.timeoutMs ?? DEFAULT_RPC_TIMEOUT_MS)

      this.pendingRequests.set(id, {
        id,
        method,
        snapshotId,
        resolveScopes: opts?.resolveScopes as ((p: unknown) => SnapshotScope[]) | undefined,
        resolve: resolve as (res: { payload: unknown; seq: number }) => void,
        reject,
        timer,
      })

      if (!this.sendJson(frame as unknown as Record<string, unknown>)) {
        this.pendingRequests.delete(id)
        clearTimeout(timer)
        if (snapshotId !== null) this.tracker.failSnapshot(snapshotId)
        reject(new Error(`Failed to send RPC ${method}`))
      }
    })
  }

  onStatus(fn: StatusListener): () => void {
    this.statusListeners.add(fn)
    return () => this.statusListeners.delete(fn)
  }

  onControl(fn: ControlListener): () => void {
    this.controlListeners.add(fn)
    return () => this.controlListeners.delete(fn)
  }

  onWelcome(fn: WelcomeListener): () => void {
    this.welcomeListeners.add(fn)
    return () => this.welcomeListeners.delete(fn)
  }

  onEvent(fn: EventListener): () => void {
    this.eventListeners.add(fn)
    return () => this.eventListeners.delete(fn)
  }

  subscribe(
    id: string,
    node_ip: string,
    name: string,
    handlers: TermSubHandlers,
    block_id?: string,
  ): number {
    const existing = this.subsById.get(id)
    if (existing) {
      this.subIdToKey.delete(existing.subId)
      this.subsById.delete(id)
    }
    const subId = existing ? existing.subId : this.allocSubId()
    const rec: SubRecord = { id, subId, node_ip, name, block_id, handlers }
    this.subsById.set(id, rec)
    this.subIdToKey.set(subId, id)
    if (this.welcomeReady && this.ws && this.ws.readyState === WebSocket.OPEN) {
      this.sendSub(rec)
    }
    return subId
  }

  unsubscribe(id: string): void {
    const existing = this.subsById.get(id)
    if (!existing) return
    this.subsById.delete(id)
    this.subIdToKey.delete(existing.subId)
    if (this.focusedId === id) this.focusedId = null
    if (this.welcomeReady) this.sendJson({ t: 'unsub', id })
  }

  sendInput(subId: number, clientSeq: number, bytes: Uint8Array): boolean {
    if (!this.welcomeReady) return false
    return this.sendBinary(packFrame(FTYPE_TERM_INPUT, subId, clientSeq, bytes))
  }

  /**
   * Native v2.1 `TERM_RESIZE` (plain cols/rows/pixel_w/pixel_h — no v2.0 `lease` field).
   */
  sendResize(subId: number, cols: number, rows: number, pixel_w?: number, pixel_h?: number): boolean {
    const payload = encodeJsonPayload({
      cols: Math.max(2, Math.floor(cols)),
      rows: Math.max(2, Math.floor(rows)),
      pixel_w: Math.max(0, Math.floor(pixel_w ?? 0)),
      pixel_h: Math.max(0, Math.floor(pixel_h ?? 0)),
    })
    return this.sendBinary(packFrame(FTYPE_TERM_RESIZE, subId, 0, payload))
  }

  focusTerm(id: string): boolean {
    this.focusedId = id
    return this.sendJson({ t: 'focus', id })
  }

  pauseTerm(id: string): boolean {
    return this.sendJson({ t: 'term_pause', id })
  }

  resumeTerm(id: string, sinceSeq: number): boolean {
    return this.sendJson({ t: 'term_resume', id, since_seq: Math.max(0, Math.floor(sinceSeq || 0)) })
  }

  requestScrollback(subId: number, beforeLine: number | null, count = 200, epoch?: number): boolean {
    const body: Record<string, unknown> = {
      before_line: beforeLine,
      count: Math.max(1, Math.min(2000, Math.floor(count))),
    }
    if (epoch !== undefined && epoch > 0) {
      body.epoch = Math.floor(epoch)
    }
    const payload = encodeJsonPayload(body)
    return this.sendBinary(packFrame(FTYPE_TERM_SCROLLBACK_REQ, subId, 0, payload))
  }

  sendJson(obj: Record<string, unknown>): boolean {
    if (!this.ws || this.ws.readyState !== WebSocket.OPEN) return false
    try {
      this.ws.send(JSON.stringify(obj))
      return true
    } catch {
      return false
    }
  }
}

export const koreWs = new KoreWsClient()
