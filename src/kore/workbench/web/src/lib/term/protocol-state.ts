// Pure, unit-testable v2.1 control & terminal wire protocol state helpers
// extracted from terminal.ts / kws.ts / client-runtime.ts.

import {
  MODE_ALT_SCREEN,
  MODE_APP_CURSOR_KEYS,
  MODE_AUTO_WRAP,
  MODE_BRACKETED_PASTE,
  MODE_CURSOR_VISIBLE,
  MODE_FOCUS_EVENTS,
  type ScrollbackChunk,
  type ViewportSnapshot,
} from './binary-wire.ts'

export interface ControlHelloOptions {
  instanceId: string
  version?: string
  label?: string
  reconnectToken?: string
  lastEventSeq?: number
  features?: string[]
  vtAbi?: string
}

/**
 * Build a strictly valid v2.1 `ControlHello` frame matching Rust `#[serde(deny_unknown_fields)]`.
 */
export function buildControlHelloFrame(opts: ControlHelloOptions): Record<string, unknown> {
  const frame: Record<string, unknown> = {
    t: 'hello',
    api_revision: 1,
    api_min_revision: 1,
    client: {
      kind: 'app',
      platform: 'web',
      name: 'kore-web',
      version: opts.version || '0.8.2',
      label: opts.label || 'Kore Web',
      instance_id: opts.instanceId,
    },
  }
  if (opts.reconnectToken) {
    frame.reconnect_token = opts.reconnectToken
    if (typeof opts.lastEventSeq === 'number' && opts.lastEventSeq > 0) {
      frame.last_seq = Math.floor(opts.lastEventSeq)
    }
  }
  if (Array.isArray(opts.features) && opts.features.length > 0) {
    const cleanFeatures = Array.from(
      new Set(opts.features.filter((f): f is string => typeof f === 'string' && f.trim().length > 0)),
    )
    if (cleanFeatures.length > 0) {
      frame.features = cleanFeatures
    }
  }
  if (typeof opts.vtAbi === 'string' && opts.vtAbi.trim().length > 0) {
    frame.vt_abi = opts.vtAbi.trim()
  }
  return frame
}

/**
 * Classify a v2.1 `EventFrame` envelope (`{ t: "event", seq, payload: { type, payload } }`)
 * and decide whether the cluster roster should refresh.
 */
export function classifyControlEvent(f: Record<string, unknown>): {
  outerType: string
  innerType: string
  shouldRefreshRoster: boolean
} {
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

  const shouldRefreshRoster =
    outerType === 'session_created' ||
    outerType === 'session_destroyed' ||
    outerType === 'session_moved' ||
    outerType === 'hosts_changed' ||
    outerType === 'block_created' ||
    outerType === 'block_closed' ||
    outerType === 'block_exited' ||
    (outerType === 'session_event' &&
      innerType !== 'client_connected' &&
      innerType !== 'client_disconnected' &&
      innerType !== 'client_connection_changed' &&
      innerType !== 'block_config_changed' &&
      innerType !== 'active_window_changed')

  return { outerType, innerType, shouldRefreshRoster }
}

/**
 * Compute updated `lastSeq` after `FTYPE_TERM_RESUME_ACK`.
 * Per PROTOCOL_V2 §2.1.1: ONLY advance `lastSeq` immediately when `deltaBytes === 0`;
 * when `deltaBytes > 0`, the immediately following `TERM_DATA` delta frame carries
 * `head_seq` and advances `lastSeq` upon delivery (preventing silent delta drops).
 */
export function computeResumeAckNextSeq(
  currentLastSeq: number,
  ackSeq: number,
  deltaBytes: number | undefined,
): number {
  const delta = typeof deltaBytes === 'number' ? deltaBytes : 0
  if (delta === 0 && ackSeq > currentLastSeq) {
    return ackSeq
  }
  return currentLastSeq
}

/**
 * Map numeric Ghostty/Kore cursor style (`0..=6`) to DECSCUSR escape sequence.
 * 0 = default, 1 = blinking block, 2 = steady block, 3 = blinking underline,
 * 4 = steady underline, 5 = blinking bar, 6 = steady bar.
 */
export function cursorStyleToDecscusr(style: number | undefined): string {
  if (typeof style !== 'number' || !Number.isInteger(style) || style < 1 || style > 6) {
    return ''
  }
  return `\x1b[${style} q`
}

/**
 * Build atomic VT100/xterm viewport restore sequence from a `KORESNP1` `ViewportSnapshot`,
 * preserving alt-screen, modes, `restore_ansi`, DECSCUSR cursor style, and cursor position.
 */
export function buildAtomicViewportRestore(snap: ViewportSnapshot): string {
  const cols = Math.max(2, snap.size.cols | 0)
  const rows = Math.max(2, snap.size.rows | 0)
  const cx = Math.max(0, Math.min(cols - 1, snap.cursor.x | 0))
  const cy = Math.max(0, Math.min(rows - 1, snap.cursor.y | 0))
  const inAlt = (snap.mode_bits & MODE_ALT_SCREEN) !== 0
  const curVis = snap.cursor.visible || (snap.mode_bits & MODE_CURSOR_VISIBLE) !== 0
  const autoWrap = (snap.mode_bits & MODE_AUTO_WRAP) !== 0 || snap.mode_bits === 0
  const bracketed = (snap.mode_bits & MODE_BRACKETED_PASTE) !== 0
  const appCursor = (snap.mode_bits & MODE_APP_CURSOR_KEYS) !== 0
  const focusEv = (snap.mode_bits & MODE_FOCUS_EVENTS) !== 0

  let vp = ''
  if (inAlt) {
    vp += '\x1b[?1049h'
  }
  vp += '\x1b[0m\x1b[2J\x1b[H'
  vp += snap.viewport_ansi || ''
  vp += '\x1b[0m'
  if (snap.restore_ansi) {
    vp += snap.restore_ansi
  }
  vp += autoWrap ? '\x1b[?7h' : '\x1b[?7l'
  if (bracketed) vp += '\x1b[?2004h'
  if (appCursor) vp += '\x1b[?1h'
  if (focusEv) vp += '\x1b[?1004h'
  vp += cursorStyleToDecscusr(snap.cursor.style)
  vp += `\x1b[${cy + 1};${cx + 1}H`
  vp += curVis ? '\x1b[?25h' : '\x1b[?25l'
  return vp
}

export interface ScrollbackCursor {
  baseLine: number
  epoch: number | undefined
  nextBefore: number | null
  fetchedLines: number
}

export function initScrollbackCursor(snap: ViewportSnapshot): ScrollbackCursor {
  const baseLine =
    typeof snap.scrollback_base_line === 'number' ? Math.max(0, snap.scrollback_base_line) : 0
  const epoch =
    typeof snap.scrollback_epoch === 'number' && snap.scrollback_epoch > 0
      ? snap.scrollback_epoch
      : undefined
  const nextBefore = epoch !== undefined ? baseLine + Math.max(0, snap.scrollback_lines) : null
  return { baseLine, epoch, nextBefore, fetchedLines: 0 }
}

export type ScrollbackStepResult =
  | { action: 'discard_epoch_mismatch' }
  | { action: 'done' }
  | { action: 'accept'; nextCursor: ScrollbackCursor; hasMore: boolean }

export function advanceScrollbackCursor(
  cursor: ScrollbackCursor,
  chunk: ScrollbackChunk | null,
  maxLines: number,
): ScrollbackStepResult {
  if (!chunk || !Array.isArray(chunk.lines) || chunk.lines.length === 0) {
    return { action: 'done' }
  }
  if (
    typeof chunk.epoch === 'number' &&
    chunk.epoch > 0 &&
    typeof cursor.epoch === 'number' &&
    cursor.epoch > 0 &&
    chunk.epoch !== cursor.epoch
  ) {
    return { action: 'discard_epoch_mismatch' }
  }
  const baseLine =
    typeof chunk.base_line === 'number' && chunk.base_line >= 0
      ? chunk.base_line
      : cursor.baseLine
  const fetchedLines = cursor.fetchedLines + chunk.lines.length
  const nextBefore = chunk.start_line
  const hasMore = chunk.start_line > baseLine && fetchedLines < maxLines
  return {
    action: 'accept',
    nextCursor: {
      baseLine,
      epoch: cursor.epoch,
      nextBefore,
      fetchedLines,
    },
    hasMore,
  }
}
