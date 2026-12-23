// Pure boundary normalizer for Rust kore-daemon `/api/v2/remote/*` responses.
// Ensures `RemoteAccessSettings` always receives complete arrays/objects/controlled inputs
// even when the daemon omits optional fields such as `logs` or SSH sub-fields.

import type { RemoteAccessConfig, RemoteStatusResp, RemoteTunnelMode } from './api.ts'

const VALID_MODES = new Set<RemoteTunnelMode>([
  'custom_url',
  'ssh_reverse',
  'cloudflared',
  'tailscale',
])

export function normalizeRemoteStatus(raw: Record<string, unknown> | null | undefined): RemoteStatusResp {
  const src = raw && typeof raw === 'object' ? raw : {}
  const cfgRaw =
    src.config && typeof src.config === 'object'
      ? (src.config as Record<string, unknown>)
      : {}
  const toolsRaw =
    src.tools && typeof src.tools === 'object'
      ? (src.tools as Record<string, unknown>)
      : {}

  const rawMode = String(cfgRaw.mode ?? src.mode ?? 'custom_url') as RemoteTunnelMode
  const mode: RemoteTunnelMode = VALID_MODES.has(rawMode) ? rawMode : 'custom_url'

  const config: RemoteAccessConfig = {
    mode,
    custom_url: typeof cfgRaw.custom_url === 'string' ? cfgRaw.custom_url : '',
    ssh_target: typeof cfgRaw.ssh_target === 'string' ? cfgRaw.ssh_target : '',
    ssh_port: typeof cfgRaw.ssh_port === 'number' && cfgRaw.ssh_port > 0 ? cfgRaw.ssh_port : 22,
    ssh_remote_bind:
      typeof cfgRaw.ssh_remote_bind === 'string' && cfgRaw.ssh_remote_bind
        ? cfgRaw.ssh_remote_bind
        : '127.0.0.1',
    ssh_remote_port:
      typeof cfgRaw.ssh_remote_port === 'number' && cfgRaw.ssh_remote_port > 0
        ? cfgRaw.ssh_remote_port
        : 18198,
    ssh_identity_file:
      typeof cfgRaw.ssh_identity_file === 'string' ? cfgRaw.ssh_identity_file : '',
    ssh_public_url: typeof cfgRaw.ssh_public_url === 'string' ? cfgRaw.ssh_public_url : '',
    auto_start: Boolean(cfgRaw.auto_start),
    ...(typeof cfgRaw.relay_url === 'string' ? { relay_url: cfgRaw.relay_url } : {}),
    ...(typeof cfgRaw.relay_token === 'string' ? { relay_token: cfgRaw.relay_token } : {}),
  }

  const rawState = String(src.state ?? 'stopped')
  const state: RemoteStatusResp['state'] =
    rawState === 'running' ||
    rawState === 'starting' ||
    rawState === 'configured' ||
    rawState === 'error'
      ? rawState
      : 'stopped'

  const lanUrl = typeof src.lan_url === 'string' ? src.lan_url : ''
  const effectiveUrl =
    typeof src.effective_url === 'string' && src.effective_url ? src.effective_url : lanUrl

  return {
    ok: src.ok !== false,
    local_port: typeof src.local_port === 'number' ? src.local_port : 0,
    lan_url: lanUrl,
    effective_url: effectiveUrl,
    mode,
    state,
    public_url: typeof src.public_url === 'string' ? src.public_url : '',
    pid: typeof src.pid === 'number' ? src.pid : null,
    started_at: typeof src.started_at === 'number' ? src.started_at : 0,
    error: typeof src.error === 'string' ? src.error : '',
    logs: Array.isArray(src.logs) ? src.logs.map((line) => String(line)) : [],
    tools: {
      ssh: Boolean(toolsRaw.ssh),
      cloudflared: Boolean(toolsRaw.cloudflared),
      tailscale: Boolean(toolsRaw.tailscale),
      frpc: Boolean(toolsRaw.frpc),
    },
    config,
    running: Boolean(src.running),
    connected: Boolean(src.connected),
    ...(typeof src.relay_url === 'string' ? { relay_url: src.relay_url } : {}),
    ...(typeof src.host_id === 'string' ? { host_id: src.host_id } : {}),
    ...(typeof src.label === 'string' ? { label: src.label } : {}),
  }
}
