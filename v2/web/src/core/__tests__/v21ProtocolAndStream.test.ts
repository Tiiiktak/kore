import assert from 'node:assert/strict'
import { describe, it } from 'node:test'
import {
  EventStreamTracker,
  eventSnapshotScope,
} from '../eventStream.ts'
import {
  API_MIN_REVISION,
  API_REVISION,
  CONTROL_PROTOCOL,
  validateInstanceId,
  type ControlWelcome,
  type EventFrame,
} from '../protocol.ts'
import { KoreWsClient, buildControlHello } from '../ws.ts'

describe('v2.1 Control Handshake & Instance ID Validation', () => {
  it('validates instance_id against daemon rules (1..64 bytes, no control chars)', () => {
    assert.equal(validateInstanceId('web_abc123def456'), true)
    assert.equal(validateInstanceId(''), false)
    assert.equal(validateInstanceId('a'.repeat(64)), true)
    assert.equal(validateInstanceId('a'.repeat(65)), false)
    assert.equal(validateInstanceId('bad\nid'), false)
    assert.equal(validateInstanceId('bad\x00id'), false)
  })

  it('builds strict v2.1 ControlHello without legacy fields', () => {
    const hello = buildControlHello({
      instanceId: 'web_test_instance_01',
      label: 'Test Web',
    })
    assert.equal(hello.t, 'hello')
    assert.equal(hello.api_revision, API_REVISION)
    assert.equal(hello.api_min_revision, API_MIN_REVISION)
    assert.equal(hello.client.kind, 'app')
    assert.equal(hello.client.platform, 'web')
    assert.equal(hello.client.instance_id, 'web_test_instance_01')
    assert.equal(hello.reconnect_token, undefined)
    assert.equal(hello.last_seq, undefined)
    // Must not carry v2.0 fields
    assert.equal('client_id' in hello, false)
    assert.equal('protocol_version' in hello, false)
  })

  it('includes reconnect_token and last_seq when resuming', () => {
    const hello = buildControlHello({
      instanceId: 'web_test_instance_01',
      reconnectToken: 'tok_resume_99',
      lastSeq: 42,
    })
    assert.equal(hello.reconnect_token, 'tok_resume_99')
    assert.equal(hello.last_seq, 42)
  })
})

describe('v2.1 Welcome, Reconnect Resume & Boot ID Detection', () => {
  const makeWelcome = (overrides?: Partial<ControlWelcome>): ControlWelcome => ({
    t: 'welcome',
    protocol: CONTROL_PROTOCOL,
    api_revision: 1,
    api_min_revision: 1,
    host_id: 'host-uuid-1',
    node_id: 'node-uuid-1',
    boot_id: 'boot-aaa',
    client: {
      id: 'client:1',
      reconnect_token: 'rtok_1',
      resumed: false,
      replayed: false,
      next_seq: 1,
    },
    ...overrides,
  })

  it('requires bootstrap on initial connection and continues seamlessly on replayed resume', () => {
    const tracker = new EventStreamTracker()
    const first = tracker.applyWelcome(makeWelcome())
    assert.equal(first.needsBootstrap, true)
    assert.equal(first.bootChanged, false)
    assert.equal(tracker.getReconnectToken(), 'rtok_1')

    // Consume events 1 and 2
    tracker.ingestEvent({
      t: 'event',
      seq: 1,
      payload: { type: 'session_created', payload: { session: { session_id: 'session:1', label: 'a' } } },
    })
    tracker.ingestEvent({
      t: 'event',
      seq: 2,
      payload: { type: 'session_created', payload: { session: { session_id: 'session:2', label: 'b' } } },
    })
    assert.equal(tracker.getLastSeq(), 2)

    // Reconnect with same boot_id + resumed + replayed
    const resumed = tracker.applyWelcome(
      makeWelcome({
        client: {
          id: 'client:1',
          reconnect_token: 'rtok_2',
          resumed: true,
          replayed: true,
          next_seq: 3,
        },
      }),
    )
    assert.equal(resumed.needsBootstrap, false)
    assert.equal(resumed.replayed, true)
    assert.equal(resumed.bootChanged, false)
    assert.equal(tracker.getLastSeq(), 2)
    assert.equal(tracker.getReconnectToken(), 'rtok_2')
  })

  it('forces fresh bootstrap and detects bootChanged when boot_id changes', () => {
    const tracker = new EventStreamTracker()
    tracker.applyWelcome(makeWelcome({ boot_id: 'boot-old' }))
    tracker.ingestEvent({ t: 'event', seq: 1, payload: { type: 'hosts_changed', payload: {} } })
    assert.equal(tracker.getLastSeq(), 1)

    const rebooted = tracker.applyWelcome(
      makeWelcome({
        boot_id: 'boot-new',
        client: {
          id: 'client:2',
          reconnect_token: 'rtok_new',
          resumed: true,
          replayed: true,
          next_seq: 1,
        },
      }),
    )
    assert.equal(rebooted.bootChanged, true)
    assert.equal(rebooted.needsBootstrap, true)
    assert.equal(tracker.getLastSeq(), 0)
  })
})

describe('v2.1 Ordered Event Stream & Snapshot Hold-Back (Rule 3)', () => {
  it('classifies event snapshot scopes matching daemon Event::snapshot_scope', () => {
    assert.deepEqual(
      eventSnapshotScope({
        type: 'session_created',
        payload: { session: { session_id: 'session:a', label: 'work' } },
      }),
      { kind: 'session_list' },
    )
    assert.deepEqual(
      eventSnapshotScope({
        type: 'session_event',
        payload: { session_id: 'session:a', event: { type: 'session_view_changed', payload: { revision: 2 } } },
      }),
      { kind: 'session', sessionId: 'session:a' },
    )
    assert.equal(
      eventSnapshotScope({
        type: 'hosts_changed',
        payload: { hosts: [] },
      }),
      null,
    )
    assert.deepEqual(
      eventSnapshotScope({
        type: 'event_dropped',
        payload: { event_type: 'block_event', session_id: 'session:z' },
      }),
      { kind: 'session', sessionId: 'session:z' },
    )
  })

  it('holds covered events during in-flight snapshot, drops seq <= response.seq, replays seq > response.seq', () => {
    const tracker = new EventStreamTracker()
    const snapId = tracker.beginSnapshot([
      { kind: 'session_list' },
      { kind: 'session', sessionId: 'session:1' },
    ])

    const ev1: EventFrame = {
      t: 'event',
      seq: 1,
      payload: {
        type: 'session_event',
        payload: { session_id: 'session:1', event: { type: 'session_view_changed', payload: { revision: 1 } } },
      },
    }
    const ev2: EventFrame = {
      t: 'event',
      seq: 2,
      payload: { type: 'hosts_changed', payload: { hosts: [] } },
    }
    const ev3: EventFrame = {
      t: 'event',
      seq: 3,
      payload: {
        type: 'session_created',
        payload: { session: { session_id: 'session:2', label: 'new' } },
      },
    }
    const ev4: EventFrame = {
      t: 'event',
      seq: 4,
      payload: {
        type: 'session_event',
        payload: { session_id: 'session:1', event: { type: 'session_view_changed', payload: { revision: 2 } } },
      },
    }

    const r1 = tracker.ingestEvent(ev1)
    assert.equal(r1.held, true)
    assert.equal(r1.dispatch.length, 0)

    // Uncovered global event dispatches immediately without waiting for snapshot
    const r2 = tracker.ingestEvent(ev2)
    assert.equal(r2.held, false)
    assert.equal(r2.dispatch.length, 1)
    assert.equal(r2.dispatch[0].seq, 2)

    const r3 = tracker.ingestEvent(ev3)
    assert.equal(r3.held, true)
    const r4 = tracker.ingestEvent(ev4)
    assert.equal(r4.held, true)
    assert.equal(tracker.heldCount(), 3)

    // Snapshot response arrives with seq = 3: ev1 (seq 1) and ev3 (seq 3) are stale & dropped; ev4 (seq 4) replays!
    const replayed = tracker.completeSnapshot(snapId, 3)
    assert.deepEqual(
      replayed.map((e) => e.seq),
      [4],
    )
    assert.equal(tracker.heldCount(), 0)
  })

  it('detects sequence gaps and ignores duplicate seq frames', () => {
    const tracker = new EventStreamTracker()
    const r1 = tracker.ingestEvent({ t: 'event', seq: 1, payload: { type: 'hosts_changed', payload: {} } })
    assert.equal(r1.gapDetected, false)
    assert.equal(r1.duplicate, false)

    const dup = tracker.ingestEvent({ t: 'event', seq: 1, payload: { type: 'hosts_changed', payload: {} } })
    assert.equal(dup.duplicate, true)
    assert.equal(dup.dispatch.length, 0)

    const gap = tracker.ingestEvent({ t: 'event', seq: 5, payload: { type: 'hosts_changed', payload: {} } })
    assert.equal(gap.gapDetected, true)
    assert.equal(tracker.getLastSeq(), 5)
  })
})

describe('KoreWsClient End-to-End v2.1 Handshake, RPC & in_flight ACK', () => {
  it('gates sub/RPC on welcome, handles snapshot hold-back, in_flight ACK, and reconnect token', async () => {
    const sent: unknown[] = []
    const sockets: FakeSocket[] = []

    class FakeSocket {
      static readonly CONNECTING = 0
      static readonly OPEN = 1
      static readonly CLOSING = 2
      static readonly CLOSED = 3

      readyState = FakeSocket.CONNECTING
      binaryType = 'arraybuffer'
      url: string
      onopen: (() => void) | null = null
      onmessage: ((ev: { data: unknown }) => void) | null = null
      onerror: (() => void) | null = null
      onclose: (() => void) | null = null

      constructor(url: string) {
        this.url = url
        sockets.push(this)
      }

      send(data: unknown): void {
        if (typeof data === 'string') sent.push(JSON.parse(data))
        else sent.push(data)
      }

      close(): void {
        this.readyState = FakeSocket.CLOSED
      }

      emitOpen(): void {
        this.readyState = FakeSocket.OPEN
        this.onopen?.()
      }

      emitText(obj: unknown): void {
        this.onmessage?.({ data: JSON.stringify(obj) })
      }
    }

    const prevWs = globalThis.WebSocket
    ;(globalThis as unknown as { WebSocket: unknown }).WebSocket = FakeSocket

    try {
      const client = new KoreWsClient()
      const acked: number[] = []
      const inFlightSeqs: number[] = []
      const dispatchedSeqs: number[] = []

      client.onEvent((ev) => dispatchedSeqs.push(ev.seq))
      client.subscribe('pane-1', '', 'blk-1', {
        getSinceSeq: () => 0,
        onFrame: () => undefined,
        onInputAck: (seq) => acked.push(seq),
        onInputInFlight: (seq) => inFlightSeqs.push(seq),
      }, 'block:b1')

      client.configure('http://127.0.0.1:8198', 'tok_secret')
      assert.equal(sockets.length, 1)

      sockets[0].emitOpen()
      // First JSON frame MUST be v2.1 hello; NO sub frame before welcome!
      const jsonBeforeWelcome = sent.filter((x): x is Record<string, unknown> => !(x instanceof Uint8Array))
      assert.equal(jsonBeforeWelcome.length, 1)
      assert.equal(jsonBeforeWelcome[0].t, 'hello')
      assert.equal(jsonBeforeWelcome[0].api_revision, 1)

      // Deliver welcome
      sockets[0].emitText({
        t: 'welcome',
        protocol: CONTROL_PROTOCOL,
        api_revision: 1,
        api_min_revision: 1,
        host_id: 'h1',
        node_id: 'n1',
        boot_id: 'boot-1',
        client: {
          id: 'client:web1',
          reconnect_token: 'rtok_abc',
          resumed: false,
          replayed: false,
          next_seq: 1,
        },
      })

      // Now sub must have been sent
      const subMsg = sent.find(
        (x): x is Record<string, unknown> => !(x instanceof Uint8Array) && (x as Record<string, unknown>).t === 'sub',
      )
      assert.ok(subMsg)
      assert.equal(subMsg?.block_id, 'block:b1')

      // Test in_flight ACK vs normal ACK
      sockets[0].emitText({
        t: 'term_input_ack',
        id: 'pane-1',
        sub_id: 1,
        client_seq: 7,
        ok: false,
        deduped: false,
        error: 'in_flight',
      })
      sockets[0].emitText({
        t: 'term_input_ack',
        id: 'pane-1',
        sub_id: 1,
        client_seq: 7,
        ok: true,
        deduped: true,
      })
      assert.deepEqual(inFlightSeqs, [7])
      assert.deepEqual(acked, [7])

      // Test RPC request with snapshot hold-back
      const rpcPromise = client.request<{ ok: boolean }>('session.bootstrap', { event_scope: 'all' }, {
        snapshotScopes: [{ kind: 'session_list' }],
      })
      const reqFrame = sent.find(
        (x): x is Record<string, unknown> => !(x instanceof Uint8Array) && (x as Record<string, unknown>).t === 'request',
      )
      assert.ok(reqFrame)
      assert.equal(reqFrame?.method, 'session.bootstrap')

      // Event 1 (<= seq 1) held and dropped; Event 2 (> seq 1) held and replayed after response
      sockets[0].emitText({
        t: 'event',
        seq: 1,
        payload: { type: 'session_created', payload: { session: { session_id: 'session:1', label: 'old' } } },
      })
      sockets[0].emitText({
        t: 'event',
        seq: 2,
        payload: { type: 'session_created', payload: { session: { session_id: 'session:2', label: 'new' } } },
      })
      assert.deepEqual(dispatchedSeqs, [])

      sockets[0].emitText({
        t: 'response',
        id: reqFrame?.id,
        seq: 1,
        payload: { ok: true },
      })

      const res = await rpcPromise
      assert.equal(res.seq, 1)
      assert.equal(res.payload.ok, true)
      // Wait one microtask for post-snapshot replay
      await Promise.resolve()
      assert.deepEqual(dispatchedSeqs, [2])

      client.disconnect()
    } finally {
      ;(globalThis as unknown as { WebSocket: unknown }).WebSocket = prevWs
    }
  })
})
