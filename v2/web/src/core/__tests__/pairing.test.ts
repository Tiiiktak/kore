import assert from 'node:assert/strict'
import { describe, it } from 'node:test'
import { buildPairingUri, parsePairingUri } from '../pairing.ts'

describe('kore://pair URI Parser & Builder', () => {
  it('parses direct url + token + label query form', () => {
    const res = parsePairingUri(
      'kore://pair?url=https%3A%2F%2Fexample.internal%3A8198&token=test_tok_123&label=Workstation',
    )
    assert.equal(res.ok, true)
    if (!res.ok) return
    assert.equal(res.baseUrl, 'https://example.internal:8198')
    assert.equal(res.token, 'test_tok_123')
    assert.equal(res.label, 'Workstation')
  })

  it('parses host + port + tls form', () => {
    const res = parsePairingUri('kore://pair?host=devbox.local&port=8198&tls=1&token=abc_xyz&name=DevBox')
    assert.equal(res.ok, true)
    if (!res.ok) return
    assert.equal(res.baseUrl, 'https://devbox.local:8198')
    assert.equal(res.token, 'abc_xyz')
    assert.equal(res.label, 'DevBox')
  })

  it('parses relay + pairing code form', () => {
    const res = parsePairingUri('kore://pair?relay=wss://relay.example.com&code=PAIR-9988&host_id=host-1')
    assert.equal(res.ok, true)
    if (!res.ok) return
    assert.equal(res.baseUrl, 'https://relay.example.com')
    assert.equal(res.code, 'PAIR-9988')
    assert.equal(res.hostId, 'host-1')
    assert.equal(res.relayUrl, 'wss://relay.example.com')
  })

  it('parses base64url JSON payload form including UTF-8 labels', () => {
    const json = JSON.stringify({
      url: 'http://localhost:8198',
      token: 'tok_b64',
      label: '主力开发机',
    })
    const bytes = new TextEncoder().encode(json)
    let bin = ''
    for (const b of bytes) bin += String.fromCharCode(b)
    const b64url = btoa(bin).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/g, '')

    const res = parsePairingUri(`kore://pair/${b64url}`)
    assert.equal(res.ok, true)
    if (!res.ok) return
    assert.equal(res.baseUrl, 'http://localhost:8198')
    assert.equal(res.token, 'tok_b64')
    assert.equal(res.label, '主力开发机')
  })

  it('roundtrips via buildPairingUri', () => {
    const uri = buildPairingUri({
      baseUrl: 'https://studio.example.net:8198/',
      token: 'tok_roundtrip',
      label: 'Studio',
      hostId: 'h-42',
    })
    assert.ok(uri.startsWith('kore://pair?'))
    const parsed = parsePairingUri(uri)
    assert.equal(parsed.ok, true)
    if (!parsed.ok) return
    assert.equal(parsed.baseUrl, 'https://studio.example.net:8198')
    assert.equal(parsed.token, 'tok_roundtrip')
    assert.equal(parsed.label, 'Studio')
    assert.equal(parsed.hostId, 'h-42')
  })

  it('rejects empty, unsupported scheme, or missing credentials', () => {
    assert.equal(parsePairingUri('').ok, false)
    assert.equal(parsePairingUri('ftp://example.com').ok, false)
    assert.equal(parsePairingUri('kore://pair?url=https://example.com:8198').ok, false)
    assert.equal(parsePairingUri('kore://pair?token=only_token').ok, false)
  })
})
