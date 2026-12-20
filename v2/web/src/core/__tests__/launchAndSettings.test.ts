import assert from 'node:assert/strict'
import { describe, it } from 'node:test'
import { createEmptyObjectModel, normalizeBlockHost } from '../objectModel.ts'
import { shellLayoutSpec } from '../rpc.ts'
import {
  applyTerminalPrefsToOptions,
  normalizeCursorStyle,
  normalizeScrollback,
} from '../../terminal/theme.ts'

describe('Agent Launch Forwarding & BlockSpec.host Normalization', () => {
  it('forwards provider, command, cwd, label, and normalized host into shellLayoutSpec', () => {
    const spec = shellLayoutSpec({
      label: 'Claude Fix',
      cwd: '/workspace/app',
      provider: 'claude',
      command: ['claude', '--resume'],
      host: 'node_gpu_01',
    })
    assert.ok('block' in spec)
    assert.equal(spec.block.flavor, 'kore.terminal.shell')
    assert.equal(spec.block.label, 'Claude Fix')
    assert.equal(spec.block.host, 'node_gpu_01')
    assert.deepEqual(spec.block.options, {
      cwd: '/workspace/app',
      provider: 'claude',
      command: ['claude', '--resume'],
    })
  })

  it('omits local host / bare IP and maps remote IP to federated node_id/host_id', () => {
    const model = {
      ...createEmptyObjectModel(),
      serverStatus: { host_id: 'mac-studio', node_id: 'node_local_1' },
      hosts: [
        {
          id: 'h1',
          label: 'GPU Box',
          host_id: 'gpu-box',
          node_id: 'node_gpu_42',
          endpoints: ['https://198.51.100.40:8198'],
          online: true,
        },
      ],
    }
    const rosterNodes = [
      { node_ip: '192.0.2.10', self: true, hostname: 'mac-studio' },
      { node_ip: '198.51.100.40', self: false, hostname: 'gpu-box' },
    ]

    // Local self IP, loopback, or daemon's own host_id -> omit host (undefined)
    assert.equal(normalizeBlockHost('192.0.2.10', model, rosterNodes), undefined)
    assert.equal(normalizeBlockHost('127.0.0.1', model, rosterNodes), undefined)
    assert.equal(normalizeBlockHost('localhost', model, rosterNodes), undefined)
    assert.equal(normalizeBlockHost('mac-studio', model, rosterNodes), undefined)

    // Remote IP matching federated host endpoint -> resolves to node_id
    assert.equal(normalizeBlockHost('198.51.100.40', model, rosterNodes), 'node_gpu_42')
    // Remote host label / host_id -> resolves to node_id
    assert.equal(normalizeBlockHost('gpu-box', model, rosterNodes), 'node_gpu_42')
    assert.equal(normalizeBlockHost('GPU Box', model, rosterNodes), 'node_gpu_42')

    // Unknown bare IP -> omitted instead of causing HostUnreachable
    assert.equal(normalizeBlockHost('203.0.113.99', model, rosterNodes), undefined)
  })
})

describe('Terminal Settings Propagation (scrollback & cursorStyle)', () => {
  it('normalizes scrollback bounds and cursor styles cleanly', () => {
    assert.equal(normalizeScrollback(25000), 25000)
    assert.equal(normalizeScrollback('50000'), 50000)
    assert.equal(normalizeScrollback(10), 100)
    assert.equal(normalizeScrollback(999999), 100000)
    assert.equal(normalizeScrollback(undefined), 10000)

    assert.equal(normalizeCursorStyle('bar'), 'bar')
    assert.equal(normalizeCursorStyle('underline'), 'underline')
    assert.equal(normalizeCursorStyle('block'), 'block')
    assert.equal(normalizeCursorStyle('invalid'), 'block')
  })

  it('propagates scrollback and cursorStyle live into xterm options', () => {
    const termOptions: {
      theme?: Record<string, unknown>
      fontSize?: number
      fontFamily?: string
      scrollback?: number
      cursorStyle?: 'block' | 'bar' | 'underline'
    } = {
      fontSize: 13,
      fontFamily: 'monospace',
      scrollback: 10000,
      cursorStyle: 'block',
    }

    const r1 = applyTerminalPrefsToOptions(termOptions, {
      theme: 'dark',
      fontSize: 13,
      fontFamily: 'monospace',
      scrollback: 50000,
      cursorStyle: 'bar',
      mobileReflow: true,
    })
    assert.equal(r1.layoutChanged, false)
    assert.equal(termOptions.scrollback, 50000)
    assert.equal(termOptions.cursorStyle, 'bar')

    const r2 = applyTerminalPrefsToOptions(termOptions, {
      theme: 'light',
      fontSize: 15,
      fontFamily: 'JetBrains Mono',
      scrollback: 2000,
      cursorStyle: 'underline',
      mobileReflow: true,
    })
    assert.equal(r2.layoutChanged, true)
    assert.equal(termOptions.scrollback, 2000)
    assert.equal(termOptions.cursorStyle, 'underline')
    assert.equal(termOptions.fontSize, 15)
  })
})
