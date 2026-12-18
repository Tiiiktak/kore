// Modular Client Telemetry & Transport Diagnostics Collector.
// Batches privacy-sanitized environment, transport (WS/SSE), terminal attach/fallback,
// resize, and JS runtime error diagnostics to `POST /api/kore/telemetry` using
// Bearer-authenticated `fetch(..., { keepalive: true })` so flushes work even when
// WebSockets are blocked or the page is transitioning to background/unload.
import { TOKEN } from '@/lib/api'
import { withBase } from '@/lib/base'
import {
  getMobileDisplayModeSnapshot,
  isCoarseTouchDevice,
  isMobileTerminalEnv,
} from '@/lib/term/mobile-display'

export interface TelemetryEvent {
  type: string
  ts: number
  data?: Record<string, unknown>
}

const TAB_ID_KEY = 'kore.telemetry.tabId'
const FLUSH_INTERVAL_MS = 5_000
const FLUSH_BATCH_SIZE = 12
const MAX_QUEUE_SIZE = 100
const MIN_FLUSH_GAP_MS = 1_500

let tabId = ''
let clientIdRef = ''
let initialized = false
let envSnapshot: Record<string, unknown> | null = null
let queue: TelemetryEvent[] = []
let flushTimer: ReturnType<typeof setTimeout> | null = null
let lastFlushAt = 0
let inflight = false

function getOrCreateTabId(): string {
  if (tabId) return tabId
  try {
    const existing = window.sessionStorage?.getItem(TAB_ID_KEY)
    if (existing) {
      tabId = existing
      return tabId
    }
  } catch {
    /* ignore storage blocked */
  }
  const rand =
    typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function'
      ? crypto.randomUUID().slice(0, 12)
      : Math.random().toString(36).slice(2, 14)
  tabId = `tab_${rand}`
  try {
    window.sessionStorage?.setItem(TAB_ID_KEY, tabId)
  } catch {
    /* ignore */
  }
  return tabId
}

function detectWebGL2(): boolean {
  try {
    const canvas = document.createElement('canvas')
    return Boolean(canvas.getContext('webgl2'))
  } catch {
    return false
  }
}

function readConnectionInfo(): Record<string, unknown> | undefined {
  try {
    const conn = (
      navigator as unknown as {
        connection?: {
          effectiveType?: string
          type?: string
          rtt?: number
          downlink?: number
          saveData?: boolean
        }
      }
    ).connection
    if (!conn) return undefined
    return {
      ...(conn.effectiveType ? { effective_type: conn.effectiveType } : {}),
      ...(conn.type ? { type: conn.type } : {}),
      ...(typeof conn.rtt === 'number' ? { rtt: conn.rtt } : {}),
      ...(typeof conn.downlink === 'number' ? { downlink: conn.downlink } : {}),
      ...(typeof conn.saveData === 'boolean' ? { save_data: conn.saveData } : {}),
    }
  } catch {
    return undefined
  }
}

export function collectClientEnv(): Record<string, unknown> {
  if (typeof window === 'undefined') return {}
  const vv = window.visualViewport
  const standalone =
    Boolean((navigator as unknown as { standalone?: boolean }).standalone) ||
    Boolean(window.matchMedia?.('(display-mode: standalone)')?.matches)
  const conn = readConnectionInfo()
  return {
    ua: typeof navigator !== 'undefined' ? navigator.userAgent.slice(0, 300) : '',
    platform: typeof navigator !== 'undefined' ? String(navigator.platform || '').slice(0, 64) : '',
    lang: typeof navigator !== 'undefined' ? String(navigator.language || '').slice(0, 32) : '',
    is_mobile: isMobileTerminalEnv(),
    coarse_touch: isCoarseTouchDevice(),
    touch_points: typeof navigator !== 'undefined' ? navigator.maxTouchPoints || 0 : 0,
    dpr: Math.round((window.devicePixelRatio || 1) * 100) / 100,
    screen: `${window.screen?.width || 0}x${window.screen?.height || 0}`,
    viewport: `${window.innerWidth}x${window.innerHeight}`,
    ...(vv
      ? {
          visual_viewport: `${Math.round(vv.width)}x${Math.round(vv.height)}`,
          vv_scale: Math.round((vv.scale || 1) * 100) / 100,
        }
      : {}),
    standalone,
    protocol: window.location?.protocol || '',
    ws_api: typeof WebSocket === 'function',
    sse_api: typeof EventSource === 'function',
    webgl2: detectWebGL2(),
    mobile_display_mode: getMobileDisplayModeSnapshot(),
    online: typeof navigator === 'undefined' ? true : navigator.onLine !== false,
    ...(conn ? { connection: conn } : {}),
  }
}

export function setTelemetryClientId(cid: string): void {
  if (cid) clientIdRef = cid
}

export function trackTelemetry(type: string, data?: Record<string, unknown>): void {
  if (typeof window === 'undefined' || !TOKEN) return
  if (queue.length >= MAX_QUEUE_SIZE) {
    queue.shift()
  }
  queue.push({
    type,
    ts: Date.now(),
    ...(data ? { data } : {}),
  })
  if (queue.length >= FLUSH_BATCH_SIZE) {
    void flushTelemetry(false)
    return
  }
  if (!flushTimer) {
    flushTimer = setTimeout(() => {
      flushTimer = null
      void flushTelemetry(false)
    }, FLUSH_INTERVAL_MS)
  }
}

export async function flushTelemetry(urgent = false): Promise<void> {
  if (typeof window === 'undefined' || !TOKEN || queue.length === 0) return
  if (typeof navigator !== 'undefined' && navigator.onLine === false) return
  const now = Date.now()
  if (!urgent && (inflight || now - lastFlushAt < MIN_FLUSH_GAP_MS)) {
    if (!flushTimer) {
      flushTimer = setTimeout(() => {
        flushTimer = null
        void flushTelemetry(false)
      }, FLUSH_INTERVAL_MS)
    }
    return
  }
  if (flushTimer) {
    clearTimeout(flushTimer)
    flushTimer = null
  }
  const batch = queue.splice(0, 40)
  lastFlushAt = now
  const payload: Record<string, unknown> = {
    tab_id: getOrCreateTabId(),
    ...(clientIdRef ? { client_id: clientIdRef } : {}),
    events: batch,
  }
  if (batch.some((e) => e.type === 'client_boot') && envSnapshot) {
    payload.env = envSnapshot
  }
  const body = JSON.stringify(payload)
  const url = withBase('/api/kore/telemetry')
  inflight = true
  try {
    await fetch(url, {
      method: 'POST',
      headers: {
        Authorization: `Bearer ${TOKEN}`,
        'Content-Type': 'application/json',
      },
      body,
      keepalive: true,
    })
  } catch {
    // Non-fatal: never disturb user session or requeue infinitely on offline errors
  } finally {
    inflight = false
    if (queue.length > 0 && !flushTimer) {
      flushTimer = setTimeout(() => {
        flushTimer = null
        void flushTelemetry(false)
      }, FLUSH_INTERVAL_MS)
    }
  }
}

export function initClientTelemetry(): void {
  if (initialized || typeof window === 'undefined' || !TOKEN) return
  initialized = true
  getOrCreateTabId()
  envSnapshot = collectClientEnv()
  trackTelemetry('client_boot', {
    online: envSnapshot.online,
    is_mobile: envSnapshot.is_mobile,
    viewport: envSnapshot.viewport,
    mobile_display_mode: envSnapshot.mobile_display_mode,
  })
  void flushTelemetry(true)

  window.addEventListener('error', (ev) => {
    trackTelemetry('page_error', {
      message: String(ev.message || '').slice(0, 240),
      filename: String(ev.filename || '').slice(0, 120),
      lineno: ev.lineno || 0,
      colno: ev.colno || 0,
    })
  })

  window.addEventListener('unhandledrejection', (ev) => {
    const r = ev.reason
    const msg = r instanceof Error ? `${r.name}: ${r.message}` : String(r || '')
    trackTelemetry('unhandled_rejection', {
      message: msg.slice(0, 240),
    })
  })

  if (typeof document !== 'undefined') {
    document.addEventListener('visibilitychange', () => {
      if (document.visibilityState === 'hidden') {
        void flushTelemetry(true)
      }
    })
  }
  window.addEventListener('pagehide', () => {
    void flushTelemetry(true)
  })
}
