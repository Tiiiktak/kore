import { describe, it } from 'node:test'
import assert from 'node:assert/strict'
import {
  advanceScrollbackCursor,
  buildAtomicViewportRestore,
  buildControlHelloFrame,
  classifyControlEvent,
  computeResumeAckNextSeq,
  cursorStyleToDecscusr,
  initScrollbackCursor,
} from '../term/protocol-state.ts'
import {
  MODE_ALT_SCREEN,
  MODE_BRACKETED_PASTE,
  MODE_CURSOR_VISIBLE,
  type ViewportSnapshot,
} from '../term/binary-wire.ts'

describe('v2.1 ControlHello & EventFrame protocol helpers', () => {
  it('builds strict v2.1 ControlHello without unknown fields or zero last_seq', () => {
    const fresh = buildControlHelloFrame({ instanceId: 'web_abc123' })
    assert.equal(fresh.t, 'hello')
    assert.equal(fresh.api_revision, 1)
    assert.equal(fresh.api_min_revision, 1)
    assert.equal('reconnect_token' in fresh, false)
    assert.equal('last_seq' in fresh, false)
    assert.deepEqual(fresh.client, {
      kind: 'app',
      platform: 'web',
      name: 'kore-web',
      version: '0.8.2',
      label: 'Kore Web',
      instance_id: 'web_abc123',
    })

    const resumed = buildControlHelloFrame({
      instanceId: 'web_abc123',
      reconnectToken: 'rt_xyz',
      lastEventSeq: 42,
    })
    assert.equal(resumed.reconnect_token, 'rt_xyz')
    assert.equal(resumed.last_seq, 42)
  })

  it('classifies v2.1 EventFrame envelopes accurately without triggering on client_connected noise', () => {
    const connNoise = classifyControlEvent({
      t: 'event',
      seq: 1,
      payload: {
        type: 'session_event',
        payload: { session_id: 's1', event: { type: 'client_connected' } },
      },
    })
    assert.equal(connNoise.shouldRefreshRoster, false)

    const blockCreated = classifyControlEvent({
      t: 'event',
      seq: 2,
      payload: {
        type: 'session_event',
        payload: { session_id: 's1', event: { type: 'block_created' } },
      },
    })
    assert.equal(blockCreated.shouldRefreshRoster, true)

    const hostsChanged = classifyControlEvent({
      t: 'event',
      seq: 3,
      payload: { type: 'hosts_changed', payload: {} },
    })
    assert.equal(hostsChanged.shouldRefreshRoster, true)
  })
})

describe('RESUME_ACK delta_bytes & KORESNP1 restore helpers', () => {
  it('never advances lastSeq prematurely when RESUME_ACK announces trailing delta_bytes > 0', () => {
    assert.equal(computeResumeAckNextSeq(100, 500, 400), 100)
    assert.equal(computeResumeAckNextSeq(100, 500, 0), 500)
    assert.equal(computeResumeAckNextSeq(500, 100, 0), 500)
  })

  it('restores DECSCUSR cursor style, restore_ansi, alt screen, and cursor coords', () => {
    assert.equal(cursorStyleToDecscusr(0), '')
    assert.equal(cursorStyleToDecscusr(5), '\x1b[5 q')
    assert.equal(cursorStyleToDecscusr(99), '')

    const snap: ViewportSnapshot = {
      size: { cols: 120, rows: 36 },
      cursor: { x: 4, y: 2, visible: true, style: 6 },
      mode_bits: MODE_ALT_SCREEN | MODE_CURSOR_VISIBLE | MODE_BRACKETED_PASTE,
      seq: 77,
      scrollback_lines: 0,
      title: 'vim',
      cwd: '/tmp',
      viewport_ansi: 'HELLO',
      scrollback_ansi: '',
      restore_ansi: '\x1b[?1002h',
    }
    const seq = buildAtomicViewportRestore(snap)
    assert.ok(seq.startsWith('\x1b[?1049h'))
    assert.ok(seq.includes('HELLO'))
    assert.ok(seq.includes('\x1b[?1002h'))
    assert.ok(seq.includes('\x1b[?2004h'))
    assert.ok(seq.includes('\x1b[6 q'))
    assert.ok(seq.includes('\x1b[3;5H'))
    assert.ok(seq.endsWith('\x1b[?25h'))
  })
})

describe('Monotonic scrollback_base_line / scrollback_epoch pagination', () => {
  it('walks backward to base_line > 0 and rejects rotated epoch chunks', () => {
    const snap: ViewportSnapshot = {
      size: { cols: 80, rows: 24 },
      cursor: { x: 0, y: 0, visible: true },
      mode_bits: 0,
      seq: 999,
      scrollback_lines: 500,
      scrollback_base_line: 10_000,
      scrollback_epoch: 3,
      title: '',
      cwd: '/tmp',
      viewport_ansi: '',
      scrollback_ansi: '',
    }
    const cur0 = initScrollbackCursor(snap)
    assert.equal(cur0.baseLine, 10_000)
    assert.equal(cur0.epoch, 3)
    assert.equal(cur0.nextBefore, 10_500)

    const stale = advanceScrollbackCursor(
      cur0,
      { start_line: 10_250, total_lines: 500, base_line: 10_000, epoch: 4, lines: ['a'] },
      2000,
    )
    assert.equal(stale.action, 'discard_epoch_mismatch')

    const page1 = advanceScrollbackCursor(
      cur0,
      { start_line: 10_250, total_lines: 500, base_line: 10_000, epoch: 3, lines: Array(250).fill('x') },
      2000,
    )
    assert.equal(page1.action, 'accept')
    if (page1.action === 'accept') {
      assert.equal(page1.hasMore, true)
      assert.equal(page1.nextCursor.nextBefore, 10_250)

      const page2 = advanceScrollbackCursor(
        page1.nextCursor,
        { start_line: 10_000, total_lines: 500, base_line: 10_000, epoch: 3, lines: Array(250).fill('y') },
        2000,
      )
      assert.equal(page2.action, 'accept')
      if (page2.action === 'accept') {
        assert.equal(page2.hasMore, false)
        assert.equal(page2.nextCursor.fetchedLines, 500)
      }
    }
  })
})
