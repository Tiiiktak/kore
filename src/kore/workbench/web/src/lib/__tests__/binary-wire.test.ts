import { describe, it } from 'node:test'
import assert from 'node:assert/strict'
import {
  FTYPE_TERM_DATA,
  FTYPE_TERM_INPUT,
  KORESNP1_MAGIC,
  crc32,
  decodeViewportSnapshotSync,
  encodeUtf8,
  packFrame,
  unpackFrame,
} from '../term/binary-wire.ts'

describe('binary-wire 12B !BBHQ framing & KORESNP1 sync decoder', () => {
  it('round-trips 12-byte binary header with subId and 64-bit seq', () => {
    const payload = encodeUtf8('hello 世界')
    const packed = packFrame(FTYPE_TERM_DATA, 42, 987654321, payload)
    const unpacked = unpackFrame(packed)
    assert.ok(unpacked)
    assert.equal(unpacked.version, 1)
    assert.equal(unpacked.ftype, FTYPE_TERM_DATA)
    assert.equal(unpacked.subId, 42)
    assert.equal(unpacked.seq, 987654321)
    assert.equal(new TextDecoder().decode(unpacked.payload), 'hello 世界')
  })

  it('rejects truncated or wrong-version frames', () => {
    assert.equal(unpackFrame(new Uint8Array(11)), null)
    const bad = packFrame(FTYPE_TERM_INPUT, 1, 1, new Uint8Array([65]))
    bad[0] = 99
    assert.equal(unpackFrame(bad), null)
  })

  it('decodes uncompressed KORESNP1 payload and verifies CRC32', () => {
    const body = encodeUtf8(
      JSON.stringify({
        size: { cols: 100, rows: 30 },
        cursor: { x: 2, y: 1, visible: true, style: 2 },
        mode_bits: 2,
        seq: 55,
        scrollback_lines: 10,
        scrollback_base_line: 1000,
        scrollback_epoch: 2,
        title: 'bash',
        cwd: '/tmp',
        viewport_ansi: 'PROMPT$',
        scrollback_ansi: '',
      }),
    )
    const buf = new Uint8Array(13 + body.byteLength)
    buf.set(KORESNP1_MAGIC, 0)
    buf[8] = 0 // uncompressed
    new DataView(buf.buffer).setUint32(9, crc32(body), false)
    buf.set(body, 13)

    const snap = decodeViewportSnapshotSync(buf)
    assert.ok(snap)
    assert.equal(snap.size.cols, 100)
    assert.equal(snap.cursor.style, 2)
    assert.equal(snap.scrollback_base_line, 1000)
    assert.equal(snap.scrollback_epoch, 2)
    assert.equal(snap.viewport_ansi, 'PROMPT$')

    // Corrupt 1 byte -> CRC mismatch returns null
    buf[14] ^= 0xff
    assert.equal(decodeViewportSnapshotSync(buf), null)
  })
})
