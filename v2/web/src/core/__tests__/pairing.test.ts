import assert from 'node:assert/strict'
import { describe, it } from 'node:test'
import { buildPairingUri, claimPairingCode, parsePairingUri } from '../pairing.ts'
import { resolveWsUrl } from '../ws.ts'

describe('kore://pair URI Parser, Builder & Claim Exchange', () => {
  it('parses real daemon v2.1 URI with host, addrs, code, fp, name, transport, exp', () => {
    const fp = `sha256:${'ab'.repeat(32)}`
    const uri =
      `kore://pair?host=studio-1` +
      `&addrs=${encodeURIComponent('https://192.0.2.10:8198,ssh://alice@192.0.2.10')}` +
      `&code=Xq3vR8pL2mN0aB7c` +
      `&fp=${encodeURIComponent(fp)}` +
      `&name=Studio` +
      `&transport=https` +
      `&exp=1999999999`

    const res = parsePairingUri(uri)
    assert.equal(res.ok, true)
    if (!res.ok) return
    assert.equal(res.hostId, 'studio-1')
    assert.equal(res.baseUrl, 'https://192.0.2.10:8198')
    assert.deepEqual(res.addrs, ['https://192.0.2.10:8198', 'ssh://alice@192.0.2.10'])
    assert.deepEqual(res.httpAddrs, ['https://192.0.2.10:8198'])
    assert.equal(res.code, 'Xq3vR8pL2mN0aB7c')
    assert.equal(res.token, undefined)
    assert.equal(res.fingerprint, fp)
    assert.equal(res.label, 'Studio')
    assert.equal(res.transport, 'https')
    assert.equal(res.expiresAt, 1999999999)
  })

  it('accepts legacy addr and a aliases for addrs', () => {
    const r1 = parsePairingUri('kore://pair?addr=http://10.0.0.5:8198&code=CODE123456')
    assert.equal(r1.ok, true)
    if (r1.ok) assert.equal(r1.baseUrl, 'http://10.0.0.5:8198')

    const r2 = parsePairingUri('kore://pair?a=10.0.0.6:8198&tls=1&code=CODE654321')
    assert.equal(r2.ok, true)
    if (r2.ok) assert.equal(r2.baseUrl, 'https://10.0.0.6:8198')
  })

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

  it('parses relay + pairing code form (both host= and host_id=)', () => {
    const res = parsePairingUri('kore://pair?relay=wss://relay.example.com&code=PAIR-9988&host_id=host-1')
    assert.equal(res.ok, true)
    if (!res.ok) return
    assert.equal(res.baseUrl, 'https://relay.example.com')
    assert.equal(res.code, 'PAIR-9988')
    assert.equal(res.hostId, 'host-1')
    assert.equal(res.relayUrl, 'wss://relay.example.com')

    const res2 = parsePairingUri('kore://pair?host=gpu-box&relay=https://relay.example.com&code=PAIR-7777')
    assert.equal(res2.ok, true)
    if (!res2.ok) return
    assert.equal(res2.hostId, 'gpu-box')
    assert.equal(res2.relayUrl, 'https://relay.example.com')
    assert.equal(res2.baseUrl, 'https://relay.example.com')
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

  it('roundtrips via buildPairingUri with fp and exp', () => {
    const fp = `sha256:${'cd'.repeat(32)}`
    const uri = buildPairingUri({
      baseUrl: 'https://studio.example.net:8198/',
      code: 'code_roundtrip_123',
      label: 'Studio',
      hostId: 'h-42',
      fingerprint: fp,
      transport: 'https',
      expiresAt: 1900000000,
    })
    assert.ok(uri.startsWith('kore://pair?'))
    const parsed = parsePairingUri(uri)
    assert.equal(parsed.ok, true)
    if (!parsed.ok) return
    assert.equal(parsed.baseUrl, 'https://studio.example.net:8198')
    assert.equal(parsed.code, 'code_roundtrip_123')
    assert.equal(parsed.label, 'Studio')
    assert.equal(parsed.hostId, 'h-42')
    assert.equal(parsed.fingerprint, fp)
    assert.equal(parsed.expiresAt, 1900000000)
  })

  it('rejects empty, unsupported scheme, or missing credentials', () => {
    assert.equal(parsePairingUri('').ok, false)
    assert.equal(parsePairingUri('ftp://example.com').ok, false)
    assert.equal(parsePairingUri('kore://pair?url=https://example.com:8198').ok, false)
    assert.equal(parsePairingUri('kore://pair?token=only_token').ok, false)
  })

  it('exchanges single-use pairing code via POST /api/v2/pair/claim with fallback across addrs', async () => {
    const parsed = parsePairingUri(
      'kore://pair?host=studio-1&addrs=https://offline.local:8198,https://192.0.2.10:8198&code=ONE_TIME_CODE_99&name=Studio',
    )
    assert.equal(parsed.ok, true)
    if (!parsed.ok) return

    const calls: Array<{ url: string; body: Record<string, unknown> }> = []
    const mockFetch: typeof fetch = async (input, init) => {
      const url = String(input)
      const body = JSON.parse(String(init?.body || '{}')) as Record<string, unknown>
      calls.push({ url, body })
      if (url.includes('offline.local')) {
        throw new Error('connect ETIMEDOUT')
      }
      return new Response(
        JSON.stringify({
          ok: true,
          token: 'kore_c_scoped_token_xyz',
          token_id: 'dev_abc123',
          scope: ['terminal', 'layout', 'fs'],
          host_id: 'studio-1',
          label: 'Studio Daemon',
          endpoints: ['https://192.0.2.10:8198'],
        }),
        { status: 200, headers: { 'content-type': 'application/json' } },
      )
    }

    const res = await claimPairingCode(parsed, { clientName: 'Kore Web', fetchFn: mockFetch })
    assert.equal(res.ok, true)
    if (!res.ok) return
    assert.equal(calls.length, 2)
    assert.equal(calls[1].url, 'https://192.0.2.10:8198/api/v2/pair/claim')
    assert.equal(calls[1].body.code, 'ONE_TIME_CODE_99')
    assert.equal(calls[1].body.client_name, 'Kore Web')
    assert.equal(calls[1].body.device_name, 'Kore Web')
    assert.equal(calls[1].body.client_kind, 'web')
    assert.equal(res.token, 'kore_c_scoped_token_xyz')
    assert.equal(res.baseUrl, 'https://192.0.2.10:8198')
    assert.equal(res.hostId, 'studio-1')
  })

  it('returns clear user-friendly errors for expired, invalid/used, or rate-limited codes', async () => {
    const expired = parsePairingUri('kore://pair?addrs=https://192.0.2.10:8198&code=OLD_CODE&exp=1000')
    assert.equal(expired.ok, true)
    if (expired.ok) {
      const r = await claimPairingCode(expired, {
        fetchFn: async () => {
          throw new Error('should not fetch expired code')
        },
      })
      assert.equal(r.ok, false)
      if (!r.ok) assert.equal(r.code, 'expired')
    }

    const valid = parsePairingUri('kore://pair?addrs=https://192.0.2.10:8198&code=USED_CODE_123')
    assert.equal(valid.ok, true)
    if (valid.ok) {
      const r401 = await claimPairingCode(valid, {
        fetchFn: async () =>
          new Response(
            JSON.stringify({ ok: false, code: 'invalid_pairing_code', error: 'invalid' }),
            { status: 401, headers: { 'content-type': 'application/json' } },
          ),
      })
      assert.equal(r401.ok, false)
      if (!r401.ok) {
        assert.equal(r401.code, 'invalid_pairing_code')
        assert.match(r401.error, /过期|已被使用/)
      }

      const r429 = await claimPairingCode(valid, {
        fetchFn: async () =>
          new Response(
            JSON.stringify({ ok: false, code: 'rate_limited', retry_after_secs: 15 }),
            { status: 429, headers: { 'content-type': 'application/json' } },
          ),
      })
      assert.equal(r429.ok, false)
      if (!r429.ok) {
        assert.equal(r429.code, 'rate_limited')
        assert.equal(r429.retryAfterSecs, 15)
      }
    }
  })

  it('resolves WebSocket URLs for both direct and kore-relay profiles', () => {
    assert.equal(
      resolveWsUrl('https://studio.example.net:8198', 'tok_direct'),
      'wss://studio.example.net:8198/ws?token=tok_direct',
    )
    assert.equal(
      resolveWsUrl('https://relay.example.com', 'tok_relay', {
        relayUrl: 'https://relay.example.com/',
        hostId: 'studio-1',
      }),
      'wss://relay.example.com/ws/client/studio-1?token=tok_relay',
    )
    assert.equal(
      resolveWsUrl('http://localhost:8198', 'tok_r2', {
        relayUrl: 'wss://edge.kore.dev/ws',
        hostId: 'gpu/node 1',
      }),
      'wss://edge.kore.dev/ws/client/gpu%2Fnode%201?token=tok_r2',
    )
  })
})
