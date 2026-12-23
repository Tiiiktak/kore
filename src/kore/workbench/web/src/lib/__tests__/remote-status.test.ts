import test from 'node:test'
import assert from 'node:assert/strict'
import { normalizeRemoteStatus } from '../remote-status.ts'

test('normalizes real Rust kore-daemon /api/v2/remote/status payload without logs or ssh fields', () => {
  const rustPayload = {
    config: {
      auto_start: false,
      custom_url: '',
      mode: 'relay',
      relay_token: '',
      relay_url: '',
    },
    connected: false,
    effective_url: 'http://198.51.100.10:8298',
    host_id: 'dev-host',
    label: 'dev-host',
    lan_url: 'http://198.51.100.10:8298',
    local_port: 8298,
    ok: true,
    public_url: '',
    relay_url: '',
    running: false,
    state: 'stopped',
    tools: { cloudflared: false, frpc: false, ssh: true, tailscale: false },
  }

  const st = normalizeRemoteStatus(rustPayload)
  assert.deepEqual(st.logs, [])
  assert.equal(st.tools.ssh, true)
  assert.equal(st.tools.cloudflared, false)
  assert.equal(st.config.mode, 'custom_url')
  assert.equal(st.config.ssh_port, 22)
  assert.equal(st.config.ssh_remote_port, 18198)
  assert.equal(st.config.ssh_target, '')
  assert.equal(st.effective_url, 'http://198.51.100.10:8298')
})
