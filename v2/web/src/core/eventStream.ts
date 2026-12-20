// Gapless Ordered Event Stream Consumer & Snapshot Hold-Back Engine.
// Implements PROTOCOL_V2.md "Ordering contract" Rules 1-3 & Event::snapshot_scope.

import type { ControlEvent, ControlWelcome, EventFrame } from './protocol.ts'

export type SnapshotScope =
  | { kind: 'session_list' }
  | { kind: 'session'; sessionId: string }
  | { kind: 'all_sessions' }

export interface WelcomeOutcome {
  needsBootstrap: boolean
  bootChanged: boolean
  replayed: boolean
  resumed: boolean
  reconnectToken: string
  clientId: string
  bootId: string
}

export interface EventConsumeResult {
  /** Events ready to apply immediately in ascending `seq` order. */
  dispatch: EventFrame[]
  /** True when a gap (`seq > lastSeq + 1`) was detected and a fresh bootstrap is recommended. */
  gapDetected: boolean
  /** True when the event was held back behind an in-flight snapshot. */
  held: boolean
  /** True when the frame was a stale/duplicate `seq <= lastSeq`. */
  duplicate: boolean
}

interface PendingSnapshot {
  id: number
  scopes: SnapshotScope[]
}

const KNOWN_GLOBAL_EVENTS = new Set([
  'hosts_changed',
  'keymap_changed',
  'client_joined',
  'client_left',
  'client_changed',
  'client_performed',
  'client_script_events_dropped',
  'client_perform_requested',
  'client_call_requested',
  'client_prompt_requested',
  'client_prompt_ended',
  'host_reachability_changed',
])

/**
 * Mirrors `kore_proto::object_model::Event::snapshot_scope`.
 * Returns the snapshot scope that covers `ev`, or `null` if no snapshot suppresses it.
 */
export function eventSnapshotScope(ev: ControlEvent): SnapshotScope | null {
  if (ev.type === 'session_event') {
    const sid = (ev.payload as { session_id?: string } | undefined)?.session_id
    return sid ? { kind: 'session', sessionId: sid } : null
  }
  if (
    ev.type === 'session_created' ||
    ev.type === 'session_destroyed' ||
    ev.type === 'session_moved'
  ) {
    return { kind: 'session_list' }
  }
  if (ev.type === 'event_dropped') {
    const p = ev.payload as { event_type?: string; session_id?: string } | undefined
    const et = p?.event_type ?? ''
    if (et === 'session_created' || et === 'session_destroyed' || et === 'session_moved') {
      return { kind: 'session_list' }
    }
    if (KNOWN_GLOBAL_EVENTS.has(et)) return null
    return p?.session_id ? { kind: 'session', sessionId: p.session_id } : null
  }
  return null
}

function scopeMatches(heldScope: SnapshotScope, snapshotScope: SnapshotScope): boolean {
  if (snapshotScope.kind === 'session_list') {
    return heldScope.kind === 'session_list'
  }
  if (snapshotScope.kind === 'all_sessions') {
    return heldScope.kind === 'session'
  }
  return heldScope.kind === 'session' && heldScope.sessionId === snapshotScope.sessionId
}

function scopesCover(scopes: SnapshotScope[], eventScope: SnapshotScope | null): boolean {
  if (!eventScope) return false
  for (const s of scopes) {
    if (scopeMatches(eventScope, s)) return true
  }
  return false
}

export class EventStreamTracker {
  private lastSeq = 0
  private bootId: string | null = null
  private reconnectToken: string | null = null
  private clientId: string | null = null
  private nextSnapshotId = 1
  private inFlightSnapshots = new Map<number, PendingSnapshot>()
  private heldEvents: EventFrame[] = []

  getLastSeq(): number {
    return this.lastSeq
  }

  getBootId(): string | null {
    return this.bootId
  }

  getReconnectToken(): string | null {
    return this.reconnectToken
  }

  getClientId(): string | null {
    return this.clientId
  }

  heldCount(): number {
    return this.heldEvents.length
  }

  resetAll(): void {
    this.lastSeq = 0
    this.bootId = null
    this.reconnectToken = null
    this.clientId = null
    this.inFlightSnapshots.clear()
    this.heldEvents = []
  }

  /**
   * Process an authoritative v2.1 `welcome` frame.
   * Determines whether reconnect replay succeeded or if the client must bootstrap fresh.
   */
  applyWelcome(welcome: ControlWelcome): WelcomeOutcome {
    const prevBoot = this.bootId
    const nextBoot = welcome.boot_id || ''
    const bootChanged = Boolean(prevBoot && nextBoot && prevBoot !== nextBoot)
    const resumed = welcome.client.resumed === true
    const replayed = resumed && welcome.client.replayed !== false && !bootChanged

    this.bootId = nextBoot || prevBoot
    this.clientId = welcome.client.id
    if (welcome.client.reconnect_token) {
      this.reconnectToken = welcome.client.reconnect_token
    }

    // Clear stale in-flight snapshot hold-backs on reconnect
    this.inFlightSnapshots.clear()
    this.heldEvents = []

    const needsBootstrap = !replayed
    if (needsBootstrap) {
      this.lastSeq = 0
    } else if (typeof welcome.client.next_seq === 'number' && welcome.client.next_seq > 1) {
      // Server guarantees replay starts at lastSeq + 1; keep lastSeq anchored at <= next_seq - 1.
      const serverFloor = welcome.client.next_seq - 1
      if (this.lastSeq === 0) this.lastSeq = serverFloor
    }

    return {
      needsBootstrap,
      bootChanged,
      replayed,
      resumed,
      reconnectToken: this.reconnectToken ?? '',
      clientId: this.clientId ?? '',
      bootId: this.bootId ?? '',
    }
  }

  /**
   * Register an in-flight snapshot (`session.bootstrap`, `session.attach`, `session.attach_all`).
   * Call BEFORE sending the RPC request frame so covered events arriving while the snapshot
   * is in flight are held back.
   */
  beginSnapshot(scopes: SnapshotScope[]): number {
    const id = this.nextSnapshotId++
    this.inFlightSnapshots.set(id, { id, scopes })
    return id
  }

  /**
   * Ingest an incoming `{"t":"event","seq","payload"}` frame.
   * Maintains gapless `seq` tracking and defers events covered by any in-flight snapshot.
   */
  ingestEvent(frame: EventFrame): EventConsumeResult {
    const seq = frame.seq
    if (!Number.isFinite(seq) || seq <= 0) {
      return { dispatch: [], gapDetected: false, held: false, duplicate: true }
    }
    if (seq <= this.lastSeq) {
      return { dispatch: [], gapDetected: false, held: false, duplicate: true }
    }
    const gapDetected = this.lastSeq > 0 && seq > this.lastSeq + 1
    this.lastSeq = seq

    const evScope = eventSnapshotScope(frame.payload)
    if (this.isHeldByAnySnapshot(evScope)) {
      this.heldEvents.push(frame)
      return { dispatch: [], gapDetected, held: true, duplicate: false }
    }

    return { dispatch: [frame], gapDetected, held: false, duplicate: false }
  }

  /**
   * Complete an in-flight snapshot once its RPC response arrives with `responseSeq`.
   * Applies Rex/Kore rule 3:
   * - Drops held events covered by `appliedScopes` whose `seq <= responseSeq`.
   * - Releases remaining held events no longer covered by any other in-flight snapshot
   *   in strictly ascending `seq` order.
   */
  completeSnapshot(
    snapshotId: number,
    responseSeq: number,
    appliedScopes?: SnapshotScope[],
  ): EventFrame[] {
    const snap = this.inFlightSnapshots.get(snapshotId)
    if (!snap) return []
    this.inFlightSnapshots.delete(snapshotId)

    const suppressScopes = appliedScopes ?? snap.scopes
    const remainingHeld: EventFrame[] = []
    const toDispatch: EventFrame[] = []

    // Sort held events by seq before filtering/replaying.
    this.heldEvents.sort((a, b) => a.seq - b.seq)

    for (const ev of this.heldEvents) {
      const evScope = eventSnapshotScope(ev.payload)
      const coveredByCompleted = scopesCover(suppressScopes, evScope)
      if (coveredByCompleted && ev.seq <= responseSeq) {
        // Stale history covered by the applied snapshot: drop it.
        continue
      }
      if (this.isHeldByAnySnapshot(evScope)) {
        remainingHeld.push(ev)
      } else {
        toDispatch.push(ev)
      }
    }

    this.heldEvents = remainingHeld
    return toDispatch
  }

  /**
   * Cancel an in-flight snapshot (e.g. RPC error/timeout) and release any held events
   * not covered by another still-active snapshot.
   */
  failSnapshot(snapshotId: number): EventFrame[] {
    if (!this.inFlightSnapshots.has(snapshotId)) return []
    this.inFlightSnapshots.delete(snapshotId)

    this.heldEvents.sort((a, b) => a.seq - b.seq)
    const remainingHeld: EventFrame[] = []
    const toDispatch: EventFrame[] = []

    for (const ev of this.heldEvents) {
      const evScope = eventSnapshotScope(ev.payload)
      if (this.isHeldByAnySnapshot(evScope)) {
        remainingHeld.push(ev)
      } else {
        toDispatch.push(ev)
      }
    }

    this.heldEvents = remainingHeld
    return toDispatch
  }

  private isHeldByAnySnapshot(eventScope: SnapshotScope | null): boolean {
    if (!eventScope || this.inFlightSnapshots.size === 0) return false
    for (const snap of this.inFlightSnapshots.values()) {
      if (scopesCover(snap.scopes, eventScope)) return true
    }
    return false
  }
}
