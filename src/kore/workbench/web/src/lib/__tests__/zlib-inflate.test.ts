import { describe, it } from 'node:test'
import assert from 'node:assert/strict'
import { constants as zc, deflateSync } from 'node:zlib'
import { inflateZlibSync } from '../term/zlib-inflate.ts'
import {
  KORESNP1_MAGIC,
  SNAPSHOT_FLAG_ZLIB,
  crc32,
  decodeViewportSnapshot,
  decodeViewportSnapshotSync,
  encodeUtf8,
  packFrame,
  unpackFrame,
} from '../term/binary-wire.ts'

function buildCompressedKoresnp1(jsonObj: unknown, level = 1): Uint8Array {
  const rawJson = encodeUtf8(JSON.stringify(jsonObj))
  const zipped = new Uint8Array(deflateSync(rawJson, { level }))
  const sum = crc32(zipped)
  const out = new Uint8Array(8 + 1 + 4 + zipped.byteLength)
  out.set(KORESNP1_MAGIC, 0)
  out[8] = SNAPSHOT_FLAG_ZLIB
  const view = new DataView(out.buffer)
  view.setUint32(9, sum, false)
  out.set(zipped, 13)
  return out
}

describe('pure-JS RFC 1950/1951 inflateZlibSync & WebView-safe KORESNP1 decoding', () => {
  it('inflates stored, fixed-Huffman, and dynamic-Huffman zlib streams identically to Node zlib', () => {
    const sample = encodeUtf8(
      Array.from({ length: 120 }, (_, i) =>
        `\x1b[38;5;${(i % 200) + 16}m[${i}] 如流移动端测试 Kore v0.8.2 — ANSI/CJK line payload ${'x'.repeat(i % 40)}\x1b[0m\r\n`,
      ).join(''),
    )
    const configs = [
      { name: 'stored (level 0)', opts: { level: 0 } },
      { name: 'fixed Huffman', opts: { level: 1, strategy: zc.Z_FIXED } },
      { name: 'dynamic fast (flate2 fast)', opts: { level: 1 } },
      { name: 'dynamic default', opts: { level: 6 } },
      { name: 'dynamic best', opts: { level: 9 } },
    ]
    for (const cfg of configs) {
      const compressed = new Uint8Array(deflateSync(sample, cfg.opts))
      const inflated = inflateZlibSync(compressed, 4 * 1024 * 1024)
      assert.ok(inflated, `inflate failed for ${cfg.name}`)
      assert.deepEqual(inflated, sample, `payload mismatch for ${cfg.name}`)
    }
  })

  it('decodes compressed KORESNP1 synchronously even when DecompressionStream is unavailable', async () => {
    const snapPayload = buildCompressedKoresnp1({
      size: { cols: 80, rows: 24 },
      cursor: { x: 4, y: 10, visible: true, style: 2 },
      mode_bits: 2,
      seq: 987654,
      scrollback_lines: 320,
      title: '如流测试终端',
      cwd: '/tmp',
      viewport_ansi: '\x1b[32mhello from compressed KORESNP1\x1b[0m\r\n'.repeat(40),
    })

    const saved = (globalThis as Record<string, unknown>).DecompressionStream
    try {
      ;(globalThis as Record<string, unknown>).DecompressionStream = undefined
      const syncDecoded = decodeViewportSnapshotSync(snapPayload)
      assert.ok(syncDecoded, 'decodeViewportSnapshotSync must decode zlib snapshots without DecompressionStream')
      assert.equal(syncDecoded.title, '如流测试终端')
      assert.equal(syncDecoded.seq, 987654)
      assert.ok(syncDecoded.viewport_ansi.includes('hello from compressed KORESNP1'))

      const asyncDecoded = await decodeViewportSnapshot(snapPayload)
      assert.ok(asyncDecoded)
      assert.equal(asyncDecoded.seq, 987654)
    } finally {
      ;(globalThis as Record<string, unknown>).DecompressionStream = saved
    }
  })

  it('rejects corrupt Adler-32 checksums, truncated streams, and enforces maxBytes limit', () => {
    const raw = encodeUtf8('A'.repeat(20_000))
    const compressed = new Uint8Array(deflateSync(raw, { level: 1 }))

    // Corrupt trailing Adler-32 byte
    const badAdler = compressed.slice()
    badAdler[badAdler.length - 1] ^= 0xff
    assert.equal(inflateZlibSync(badAdler, 1024 * 1024), null)

    // Truncated stream
    assert.equal(inflateZlibSync(compressed.subarray(0, 10), 1024 * 1024), null)

    // Decompression bomb cap
    assert.throws(() => inflateZlibSync(compressed, 1024), RangeError)
  })

  it('packFrame / unpackFrame round-trips >32-bit sequence numbers using 32-bit DataView ops', () => {
    const bigSeq = 0x1_0000_0042 // 4294967362 (> 2^32)
    const packed = packFrame(0x02, 7, bigSeq, encodeUtf8('ok'))
    const unpacked = unpackFrame(packed)
    assert.ok(unpacked)
    assert.equal(unpacked.subId, 7)
    assert.equal(unpacked.seq, bigSeq)
    assert.equal(unpacked.seqBigInt, BigInt(bigSeq))
  })
})
