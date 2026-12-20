import type { WsConnState } from './types'
import { normalizeBaseUrl } from './utils'
import {
  type DecodedFrame, FTYPE_PING, FTYPE_TERM_INPUT, FTYPE_TERM_RESIZE,
  FTYPE_TERM_SCROLLBACK_REQ, encodeJsonPayload, packFrame, unpackFrame,
} from './wire'

export interface TermSubHandlers {
  getSinceSeq: () => number
  onFrame: (f: DecodedFrame) => void
  onInputAck?: (clientSeq: number) => void
  onGeom?: (cols: number, rows: number) => void
  onError?: (err: string) => void
  onDisconnect?: () => void
  /** Called right after bound `hello` completes and BEFORE `sub` is sent on open/reconnect. */
  onHelloReady?: (restarted: boolean) => void
  onReconnect?: (restarted: boolean) => void
}

interface SubRecord {
  id: string
  subId: number
  node_ip: string
  name: string
  handlers: TermSubHandlers
}

type StatusListener = (st: WsConnState, rttMs: number | null) => void
type ControlListener = (msg: Record<string, unknown>) => void

const PING_INTERVAL_MS = 15_000
const WATCHDOG_TIMEOUT_MS = 45_000
const MAX_BACKOFF_MS = 10_000

class KoreWsClient {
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
  private subsById = new Map<string, SubRecord>()
  private subIdToKey = new Map<number, string>()
  private nextSubId = 1
  private focusedId: string | null = null
  private lastBootId: string | null = null
  private reconnectToken: string | null = null
  private lastEventSeq = 0
  private helloReady = false
  private pendingOpenIsReconnect = false
  private readonly clientId = `web_${typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function' ? crypto.randomUUID().replace(/-/g, '').slice(0, 12) : Math.random().toString(36).slice(2, 14)}`

  constructor() {
    if (typeof window === 'undefined') return
    const wake = () => {
      if (!this.intentionalClose && this.wsUrl && this.connState !== 'open' && this.connState !== 'connecting') {
        this.attempt = 0
        this.connectNow()
      }
    }
    window.addEventListener('online', wake)
    window.addEventListener('offline', () => { if (this.connState !== 'idle') this.setStatus('offline') })
    document.addEventListener('visibilitychange', () => { if (document.visibilityState === 'visible') wake() })
  }

  private buildWsUrl(baseUrl: string, token: string): string {
    const wsBase = normalizeBaseUrl(baseUrl).replace(/^https:/i, 'wss:').replace(/^http:/i, 'ws:')
    const qs = token.trim() ? `?token=${encodeURIComponent(token.trim())}` : ''
    return `${wsBase}/ws${qs}`
  }

  private setStatus(next: WsConnState): void {
    if (this.connState === next) return
    this.connState = next
    this.emitStatus()
  }

  private emitStatus(): void {
    for (const fn of this.statusListeners) { try { fn(this.connState, this.lastRttMs) } catch { /* ignore */ } }
  }

  private clearTimers(): void {
    if (this.reconnectTimer !== null) { clearTimeout(this.reconnectTimer); this.reconnectTimer = null }
    if (this.pingTimer !== null) { clearInterval(this.pingTimer); this.pingTimer = null }
  }

  private allocSubId(): number {
    for (let i = 0; i < 65534; i++) {
      const cand = this.nextSubId
      this.nextSubId = this.nextSubId >= 65534 ? 1 : this.nextSubId + 1
      if (!this.subIdToKey.has(cand)) return cand
    }
    return 1
  }

  configure(baseUrl: string, token: string): void {
    const nextUrl = this.buildWsUrl(baseUrl, token)
    this.intentionalClose = false
    if (nextUrl === this.wsUrl && this.ws && (this.ws.readyState === WebSocket.OPEN || this.ws.readyState === WebSocket.CONNECTING)) return
    this.wsUrl = nextUrl
    this.attempt = 0
    this.hasOpenedOnce = false
    this.lastBootId = null
    this.reconnectToken = null
    this.lastEventSeq = 0
    this.helloReady = false
    this.pendingOpenIsReconnect = false
    this.closeSocketOnly()
    this.connectNow()
  }

  disconnect(): void {
    this.intentionalClose = true
    this.wsUrl = ''
    this.closeSocketOnly()
    this.lastRttMs = null
    this.setStatus('idle')
  }

  private closeSocketOnly(): void {
    this.clearTimers()
    this.helloReady = false
    if (!this.ws) return
    const sock = this.ws
    this.ws = null
    sock.onopen = sock.onmessage = sock.onerror = sock.onclose = null
    try { sock.close() } catch { /* ignore */ }
  }

  private connectNow(): void {
    if (!this.wsUrl || this.intentionalClose) return
    this.closeSocketOnly()
    const offline = typeof navigator !== 'undefined' && navigator.onLine === false
    this.setStatus(offline ? 'offline' : this.hasOpenedOnce ? 'reconnecting' : 'connecting')

    let sock: WebSocket
    try { sock = new WebSocket(this.wsUrl) } catch { this.scheduleReconnect(); return }
    sock.binaryType = 'arraybuffer'
    this.ws = sock

    sock.onopen = () => {
      if (this.ws !== sock) return
      const isReconnect = this.hasOpenedOnce
      this.hasOpenedOnce = true
      this.attempt = 0
      this.lastRxAt = Date.now()
      this.setStatus('open')
      this.startHeartbeat()

      this.helloReady = false
      this.pendingOpenIsReconnect = isReconnect
      const hello: Record<string, unknown> = {
        t: 'hello',
        api_revision: 1,
        api_min_revision: 1,
        client: {
          kind: 'app',
          platform: 'web',
          name: 'kore-web',
          instance_id: this.clientId,
          label: 'Kore Web',
        },
      }
      if (this.reconnectToken) {
        hello.reconnect_token = this.reconnectToken
        hello.last_seq = this.lastEventSeq
      }
      this.sendJson(hello)
      this.sendBinaryPing()
    }

    sock.onmessage = (ev) => {
      if (this.ws !== sock) return
      this.lastRxAt = Date.now()
      if (typeof ev.data === 'string') this.handleText(ev.data)
      else if (ev.data instanceof ArrayBuffer) this.handleBinary(ev.data)
      else if (ev.data instanceof Blob) ev.data.arrayBuffer().then((b) => this.handleBinary(b)).catch(() => undefined)
    }

    sock.onclose = () => {
      if (this.ws !== sock) return
      this.ws = null
      this.clearTimers()
      for (const sub of this.subsById.values()) { try { sub.handlers.onDisconnect?.() } catch { /* ignore */ } }
      if (!this.intentionalClose) this.scheduleReconnect()
    }
  }

  private scheduleReconnect(): void {
    if (this.intentionalClose || !this.wsUrl) return
    this.setStatus(typeof navigator !== 'undefined' && navigator.onLine === false ? 'offline' : 'reconnecting')
    const base = Math.min(MAX_BACKOFF_MS, 500 * Math.pow(2, Math.min(this.attempt, 5)))
    const delay = Math.round(base * (0.85 + Math.random() * 0.3))
    this.attempt += 1
    this.reconnectTimer = setTimeout(() => { this.reconnectTimer = null; this.connectNow() }, delay)
  }

  private startHeartbeat(): void {
    if (this.pingTimer !== null) clearInterval(this.pingTimer)
    this.pingTimer = setInterval(() => {
      if (!this.ws || this.ws.readyState !== WebSocket.OPEN) return
      if (Date.now() - this.lastRxAt > WATCHDOG_TIMEOUT_MS) { try { this.ws.close() } catch { /* ignore */ }; return }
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
    if (this.lastRttMs !== rtt) { this.lastRttMs = rtt; this.emitStatus() }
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
    if (sub) { try { sub.handlers.onFrame(frame) } catch { /* ignore */ } }
  }

  private handleText(raw: string): void {
    let msg: Record<string, unknown>
    try {
      const parsed = JSON.parse(raw)
      if (!parsed || typeof parsed !== 'object') return
      msg = parsed as Record<string, unknown>
    } catch { return }

    const t = typeof msg.t === 'string' ? msg.t : ''
    if (t === 'welcome') {
      const bootId = typeof msg.boot_id === 'string' && msg.boot_id ? msg.boot_id : null
      const clientObj = msg.client && typeof msg.client === 'object' ? (msg.client as Record<string, unknown>) : null
      if (clientObj && typeof clientObj.reconnect_token === 'string' && clientObj.reconnect_token) {
        this.reconnectToken = clientObj.reconnect_token
      }
      if (!clientObj || clientObj.resumed !== true || clientObj.replayed === false) {
        this.lastEventSeq = 0
      }
      if (!this.helloReady) {
        const isReconnect = this.pendingOpenIsReconnect
        const restarted = isReconnect && Boolean(this.lastBootId && (!bootId || bootId !== this.lastBootId))
        this.lastBootId = bootId
        this.helloReady = true
        this.pendingOpenIsReconnect = false
        for (const sub of this.subsById.values()) {
          try { sub.handlers.onHelloReady?.(restarted) } catch { /* ignore */ }
          this.sendSub(sub)
          try { sub.handlers.onReconnect?.(restarted) } catch { /* ignore */ }
        }
        if (this.focusedId && this.subsById.has(this.focusedId)) {
          this.sendJson({ t: 'focus', id: this.focusedId })
        }
      } else if (bootId) {
        this.lastBootId = bootId
      }
    } else if (t === 'event') {
      if (typeof msg.seq === 'number' && msg.seq > this.lastEventSeq) {
        this.lastEventSeq = msg.seq
      }
    } else if (t === 'pong' && typeof msg.ts === 'number') this.updateRtt(msg.ts)
    else if (t === 'term_input_ack') {
      const sub = this.resolveSub(msg)
      if (sub && typeof msg.client_seq === 'number') sub.handlers.onInputAck?.(msg.client_seq)
    } else if (t === 'geom') {
      const sub = this.resolveSub(msg)
      if (sub && typeof msg.cols === 'number' && typeof msg.rows === 'number') sub.handlers.onGeom?.(msg.cols, msg.rows)
    } else if (t === 'err') {
      const sub = this.resolveSub(msg)
      if (sub) sub.handlers.onError?.(String(msg.error ?? 'WebSocket error'))
    }
    for (const fn of this.controlListeners) { try { fn(msg) } catch { /* ignore */ } }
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
    this.sendJson({
      t: 'sub', id: sub.id, sub_id: sub.subId, node_ip: sub.node_ip, name: sub.name,
      since_seq: Math.max(0, Math.floor(sub.handlers.getSinceSeq() || 0)), want_scrollback: false,
    })
  }

  private sendBinary(bytes: Uint8Array<ArrayBuffer>): boolean {
    if (!this.ws || this.ws.readyState !== WebSocket.OPEN) return false
    try { this.ws.send(bytes); return true } catch { return false }
  }

  state(): WsConnState { return this.connState }
  rttMs(): number | null { return this.lastRttMs }

  onStatus(fn: StatusListener): () => void {
    this.statusListeners.add(fn)
    return () => this.statusListeners.delete(fn)
  }

  onControl(fn: ControlListener): () => void {
    this.controlListeners.add(fn)
    return () => this.controlListeners.delete(fn)
  }

  subscribe(id: string, node_ip: string, name: string, handlers: TermSubHandlers): number {
    const existing = this.subsById.get(id)
    if (existing) { this.subIdToKey.delete(existing.subId); this.subsById.delete(id) }
    const subId = existing ? existing.subId : this.allocSubId()
    const rec: SubRecord = { id, subId, node_ip, name, handlers }
    this.subsById.set(id, rec)
    this.subIdToKey.set(subId, id)
    if (this.helloReady && this.ws && this.ws.readyState === WebSocket.OPEN) this.sendSub(rec)
    return subId
  }

  unsubscribe(id: string): void {
    const existing = this.subsById.get(id)
    if (!existing) return
    this.subsById.delete(id)
    this.subIdToKey.delete(existing.subId)
    if (this.focusedId === id) this.focusedId = null
    if (this.helloReady) this.sendJson({ t: 'unsub', id })
  }

  sendInput(subId: number, clientSeq: number, bytes: Uint8Array): boolean {
    if (!this.helloReady) return false
    return this.sendBinary(packFrame(FTYPE_TERM_INPUT, subId, clientSeq, bytes))
  }

  sendResize(subId: number, cols: number, rows: number, pixel_w?: number, pixel_h?: number, lease?: 'take' | 'request' | 'disown'): boolean {
    const payload = encodeJsonPayload({
      cols: Math.max(2, Math.floor(cols)), rows: Math.max(2, Math.floor(rows)),
      pixel_w: Math.max(0, Math.floor(pixel_w ?? 0)), pixel_h: Math.max(0, Math.floor(pixel_h ?? 0)),
      lease: lease ?? 'take',
    })
    return this.sendBinary(packFrame(FTYPE_TERM_RESIZE, subId, 0, payload))
  }

  ownBlock(node_ip: string, name: string, action: 'take' | 'request' | 'disown', geom?: { cols: number; rows: number; pixel_w?: number; pixel_h?: number }): boolean {
    return this.sendJson({
      t: 'own_block', node_ip, name, action,
      ...(geom ? {
        cols: Math.max(2, Math.floor(geom.cols)), rows: Math.max(2, Math.floor(geom.rows)),
        pixel_w: Math.max(0, Math.floor(geom.pixel_w ?? 0)), pixel_h: Math.max(0, Math.floor(geom.pixel_h ?? 0)),
      } : {}),
    })
  }

  focusTerm(id: string): boolean {
    this.focusedId = id
    return this.sendJson({ t: 'focus', id })
  }

  pauseTerm(id: string): boolean { return this.sendJson({ t: 'term_pause', id }) }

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
    try { this.ws.send(JSON.stringify(obj)); return true } catch { return false }
  }
}

export const koreWs = new KoreWsClient()
