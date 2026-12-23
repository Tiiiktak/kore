import { describe, it } from 'node:test'
import assert from 'node:assert/strict'
import { chunkPastePayload, inspectPasteSafety } from '../term/paste-guard.ts'

describe('paste-guard safety inspection & UTF-8 64 KiB chunking', () => {
  it('allows benign single-line text including tabs and CJK', () => {
    const r = inspectPasteSafety('git status --short\t# 检查状态')
    assert.equal(r.unsafe, false)
    assert.equal(r.hasNewline, false)
    assert.equal(r.hasDangerousControl, false)
    assert.equal(r.lineCount, 1)
  })

  it('flags multi-line paste and raw ESC/NUL control characters as unsafe', () => {
    const multi = inspectPasteSafety('rm -rf /tmp/foo\necho done\n')
    assert.equal(multi.unsafe, true)
    assert.equal(multi.hasNewline, true)
    assert.equal(multi.lineCount, 2)

    const esc = inspectPasteSafety('hello\x1b[31mworld')
    assert.equal(esc.unsafe, true)
    assert.equal(esc.hasDangerousControl, true)

    const nul = inspectPasteSafety('abc\x00def')
    assert.equal(nul.unsafe, true)
    assert.equal(nul.hasDangerousControl, true)
  })

  it('chunks large CJK + emoji payloads without splitting multi-byte characters', () => {
    const unit = '你好世界🚀abc123'
    const big = unit.repeat(12_000) // > 200 KiB UTF-8
    const chunks = chunkPastePayload(big, 65536)
    assert.ok(chunks.length >= 3)
    const enc = new TextEncoder()
    for (const c of chunks) {
      assert.ok(enc.encode(c).byteLength <= 65536, 'chunk exceeded byte limit')
      // Ensure no lone surrogate at boundaries
      assert.equal(new TextDecoder('utf-8', { fatal: true }).decode(enc.encode(c)), c)
    }
    assert.equal(chunks.join(''), big)
  })
})
