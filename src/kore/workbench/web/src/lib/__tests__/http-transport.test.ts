import { describe, it } from 'node:test'
import assert from 'node:assert/strict'
import {
  HTTP_POLL_MAX_BYTES,
  HTTP_POLL_MAX_FRAMES,
  HTTP_POLL_WAIT_MS,
  HTTP_PREFER_STORAGE_KEY,
  b64Decode,
  b64DecodeToArrayBuffer,
  b64Encode,
  encodeHttpBinaryFrame,
  encodeHttpTextFrame,
  httpAuthHeaders,
  httpCloseReason,
  httpTransportUrl,
  readPreferHttpFlag,
  takeHttpOutboundBatch,
  writePreferHttpFlag,
} from '../term/http-transport.ts'

function makeStorage() {
  const map = new Map<string, string>()
  return {
    getItem: (k: string) => map.get(k) ?? null,
    setItem: (k: string, v: string) => {
      map.set(k, v)
    },
  }
}

describe('HTTP fallback transport helpers', () => {
  it('builds transport endpoint URLs with BASE prefix and poll query', () => {
    assert.equal(httpTransportUrl('', 'open'), '/api/v2/transport/open')
    assert.equal(httpTransportUrl('/gw/x', 'open'), '/gw/x/api/v2/transport/open')
    assert.equal(
      httpTransportUrl('/gw/x', 'send', 'abc123'),
      '/gw/x/api/v2/transport/send?sid=abc123',
    )
    assert.equal(
      httpTransportUrl('/gw/x', 'close', 'abc123'),
      '/gw/x/api/v2/transport/close?sid=abc123',
    )
    assert.equal(
      httpTransportUrl('/gw/x', 'poll', 'abc123'),
      `/gw/x/api/v2/transport/poll?sid=abc123&wait_ms=${HTTP_POLL_WAIT_MS}&max_frames=${HTTP_POLL_MAX_FRAMES}&max_bytes=${HTTP_POLL_MAX_BYTES}`,
    )
  })

  it('builds Bearer auth headers', () => {
    assert.deepEqual(httpAuthHeaders('tok_1'), { Authorization: 'Bearer tok_1' })
    assert.deepEqual(httpAuthHeaders('tok_1', true), {
      Authorization: 'Bearer tok_1',
      'Content-Type': 'application/json',
    })
    assert.deepEqual(httpAuthHeaders('  '), {})
  })

  it('round-trips base64 for empty, small, and multi-chunk binary payloads', () => {
    assert.equal(b64Encode(new Uint8Array(0)), '')
    assert.deepEqual(b64Decode(''), new Uint8Array(0))

    const small = new Uint8Array([0, 1, 2, 250, 251, 252, 253, 254, 255])
    const encSmall = b64Encode(small)
    assert.equal(encSmall, Buffer.from(small).toString('base64'))
    assert.deepEqual(b64Decode(encSmall), small)

    const big = new Uint8Array(100_000)
    for (let i = 0; i < big.length; i++) big[i] = (i * 31 + 7) & 0xff
    const encBig = b64Encode(big)
    assert.equal(encBig, Buffer.from(big).toString('base64'))
    assert.deepEqual(b64Decode(encBig), big)

    // Chunk-boundary sizes (B64_CHUNK_BYTES = 32766)
    for (const n of [32765, 32766, 32767, 65532, 65533]) {
      const bytes = new Uint8Array(n)
      for (let i = 0; i < n; i++) bytes[i] = (i * 17) & 0xff
      const enc = b64Encode(bytes)
      assert.equal(enc, Buffer.from(bytes).toString('base64'), `encode n=${n}`)
      assert.deepEqual(b64Decode(enc), bytes, `decode n=${n}`)
    }
  })

  it('decodes base64 to an independent ArrayBuffer', () => {
    const bytes = new Uint8Array([1, 2, 3, 4, 5])
    const ab = b64DecodeToArrayBuffer(b64Encode(bytes))
    assert.ok(ab instanceof ArrayBuffer)
    assert.equal(ab.byteLength, 5)
    assert.deepEqual(new Uint8Array(ab), bytes)
  })

  it('encodes text and binary outbound frames per daemon contract', () => {
    assert.deepEqual(encodeHttpTextFrame('{"t":"ping"}'), { t: 'text', d: '{"t":"ping"}' })
    const frame = new Uint8Array([1, 2, 3, 4])
    assert.deepEqual(encodeHttpBinaryFrame(frame), {
      t: 'bin',
      d: Buffer.from(frame).toString('base64'),
    })
  })

  it('persists and reads the preferHttp tab-session flag', () => {
    const storage = makeStorage()
    assert.equal(readPreferHttpFlag(storage), false)
    writePreferHttpFlag(storage)
    assert.equal(storage.getItem(HTTP_PREFER_STORAGE_KEY), '1')
    assert.equal(readPreferHttpFlag(storage), true)
    // Throwing storage is tolerated
    const broken = {
      getItem: () => {
        throw new Error('blocked')
      },
      setItem: () => {
        throw new Error('blocked')
      },
    }
    assert.equal(readPreferHttpFlag(broken), false)
    assert.doesNotThrow(() => writePreferHttpFlag(broken))
    assert.equal(readPreferHttpFlag(null), false)
  })

  it('drains outbound batches respecting frame and byte caps', () => {
    const queue = [
      { t: 'text' as const, d: 'aaaa' },
      { t: 'text' as const, d: 'bbbb' },
      { t: 'text' as const, d: 'cccc' },
    ]
    const first = takeHttpOutboundBatch(queue, 2, 1024)
    assert.equal(first.length, 2)
    assert.equal(queue.length, 1)
    const second = takeHttpOutboundBatch(queue, 10, 3)
    // Always returns at least one frame even when it exceeds maxBytes
    assert.equal(second.length, 1)
    assert.equal(queue.length, 0)
    assert.deepEqual(takeHttpOutboundBatch(queue, 10, 1024), [])

    const bigQueue = Array.from({ length: 600 }, (_, i) => ({ t: 'text' as const, d: `f${i}` }))
    const batch = takeHttpOutboundBatch(bigQueue, 512, 1024 * 1024)
    assert.equal(batch.length, 512)
    assert.equal(bigQueue.length, 88)
  })

  it('maps close frames to WS-compatible drop reasons', () => {
    assert.equal(httpCloseReason(4008, ''), 'Stream fell behind — resyncing…')
    assert.equal(httpCloseReason(1008, 'http transport backlog exceeded'), 'http transport backlog exceeded')
    assert.equal(httpCloseReason(1000, 'session closed'), undefined)
    assert.equal(httpCloseReason(1000, ''), undefined)
    assert.equal(httpCloseReason(1006, ''), 'Disconnected (1006)')
    assert.equal(httpCloseReason(1011, 'boom'), 'boom')
  })
})
