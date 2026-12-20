// ACP Agent Bridge command builder & friendly host label resolution helpers.

import type { HostEntry, ServerStatus } from './protocol.ts'
import type { RosterData, ServerProfile } from './types.ts'

export interface AcpQuickAgent {
  id: string
  label: string
  driver: string
  command: string
}

export const ACP_QUICK_AGENTS: readonly AcpQuickAgent[] = [
  { id: 'claude', label: 'Claude ACP', driver: 'claude', command: 'claude-code-acp' },
  { id: 'codex', label: 'Codex ACP', driver: 'codex', command: 'codex-acp' },
  { id: 'opencode', label: 'OpenCode ACP', driver: 'opencode', command: 'opencode acp' },
  { id: 'gemini', label: 'Gemini ACP', driver: 'gemini', command: 'gemini --experimental-acp' },
  { id: 'agy', label: 'AGY ACP', driver: 'antigravity', command: 'agy' },
  { id: 'goose', label: 'Goose ACP', driver: 'goose', command: 'goose acp' },
] as const

const PRESET_TO_ACP_CMD: Record<string, string[]> = {
  claude: ['claude-code-acp'],
  codex: ['codex-acp'],
  opencode: ['opencode', 'acp'],
  gemini: ['gemini', '--experimental-acp'],
  agy: ['agy'],
  antigravity: ['agy'],
  goose: ['goose', 'acp'],
  acp: ['claude-code-acp'],
}

/**
 * Split a command string into argv tokens while respecting single/double quotes and backslash escapes.
 */
export function splitShellTokens(raw: string): string[] {
  const out: string[] = []
  let cur = ''
  let quote: '"' | "'" | null = null
  let escaped = false

  for (let i = 0; i < raw.length; i += 1) {
    const ch = raw[i]
    if (escaped) {
      cur += ch
      escaped = false
      continue
    }
    if (ch === '\\' && quote !== "'") {
      escaped = true
      continue
    }
    if (quote) {
      if (ch === quote) {
        quote = null
      } else {
        cur += ch
      }
      continue
    }
    if (ch === '"' || ch === "'") {
      quote = ch
      continue
    }
    if (/\s/.test(ch)) {
      if (cur.length > 0) {
        out.push(cur)
        cur = ''
      }
      continue
    }
    cur += ch
  }
  if (escaped) cur += '\\'
  if (cur.length > 0) out.push(cur)
  return out
}

/**
 * Build a `kore acp -- <cmd...>` argv array for launching any ACP-speaking agent cleanly.
 * Avoids double-wrapping if the user already entered `kore acp ...`.
 */
export function buildAcpBridgeCommand(rawCommand: string, presetId?: string): string[] {
  const tokens = splitShellTokens(rawCommand.trim())
  if (tokens.length === 0) {
    const key = (presetId || 'acp').trim().toLowerCase()
    const fallback = PRESET_TO_ACP_CMD[key] ?? ['claude-code-acp']
    return ['kore', 'acp', '--', ...fallback]
  }

  const head = tokens[0].toLowerCase()
  const isKoreAcp =
    (head === 'kore' || head.endsWith('/kore')) &&
    tokens.length >= 2 &&
    tokens[1].toLowerCase() === 'acp'
  if (isKoreAcp) {
    if (tokens.length === 2) {
      const key = (presetId || 'acp').trim().toLowerCase()
      return ['kore', 'acp', '--', ...(PRESET_TO_ACP_CMD[key] ?? ['claude-code-acp'])]
    }
    return tokens
  }

  const normalized = tokens[0] === '--' ? tokens.slice(1) : tokens
  if (normalized.length === 0) {
    return ['kore', 'acp', '--', 'claude-code-acp']
  }
  return ['kore', 'acp', '--', ...normalized]
}

/**
 * Infer a provider icon/driver token from an ACP command argv (after `kore acp --`).
 */
export function inferAcpProvider(argv: string[], fallbackDriver?: string): string {
  const dashIdx = argv.indexOf('--')
  const agentTokens = dashIdx >= 0 ? argv.slice(dashIdx + 1) : argv
  const joined = agentTokens.join(' ').toLowerCase()
  if (joined.includes('claude')) return 'claude'
  if (joined.includes('codex')) return 'codex'
  if (joined.includes('opencode')) return 'opencode'
  if (joined.includes('gemini')) return 'gemini'
  if (joined.includes('agy') || joined.includes('antigravity')) return 'antigravity'
  if (joined.includes('goose')) return 'goose'
  if (joined.includes('aider')) return 'aider'
  if (joined.includes('cursor')) return 'cursor'
  if (fallbackDriver && fallbackDriver !== 'shell') return fallbackDriver
  return 'acp'
}

const UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i
const RAW_HOST_URL_RE = /^(?:https?:\/\/)?(?:\d{1,3}\.){3}\d{1,3}(?::\d+)?$/i

export function isUuidLike(value?: string | null): boolean {
  return Boolean(value && UUID_RE.test(value.trim()))
}

export function isFriendlyLabel(value?: string | null): boolean {
  const s = (value || '').trim()
  if (!s) return false
  if (isUuidLike(s)) return false
  if (RAW_HOST_URL_RE.test(s)) return false
  const lower = s.toLowerCase()
  if (lower === 'local' || lower === 'localhost' || lower === '127.0.0.1' || lower === '::1') return false
  return true
}

/**
 * Resolve a human-friendly host display label for a given node IP, host_id, or node_id.
 * Prefers daemon `--label` (via `roster.labels.nodes`), federated host `label`, non-raw active profile name,
 * and OS hostname — never leaking a raw UUID when any friendly label is available.
 */
export function resolveFriendlyHostLabel(opts: {
  ipOrId?: string | null
  roster?: RosterData | null
  hosts?: HostEntry[]
  serverStatus?: ServerStatus | null
  activeProfile?: ServerProfile | null
}): string {
  const key = (opts.ipOrId || '').trim()
  const roster = opts.roster
  const nodes = roster?.nodes ?? []
  const selfNode = nodes.find((n) => n.self)

  // 1. Explicit daemon/user label in roster.labels.nodes (populated from daemon `--label`)
  if (key) {
    const direct = roster?.labels?.nodes?.[key]?.name?.trim()
    if (direct && !isUuidLike(direct)) return direct
  }

  // 2. Match in federated v2.1 `model.hosts`
  if (key && opts.hosts?.length) {
    const hit = opts.hosts.find(
      (h) =>
        h.node_id === key ||
        h.host_id === key ||
        h.id === key ||
        (h.endpoints ?? []).some((ep) => ep.includes(key)),
    )
    if (hit?.label?.trim() && !isUuidLike(hit.label)) return hit.label.trim()
  }

  // 3. Determine whether key refers to the primary (self) daemon
  const isSelf =
    !key ||
    key === selfNode?.node_ip ||
    key === opts.serverStatus?.host_id ||
    key === opts.serverStatus?.node_id

  if (isSelf) {
    if (selfNode) {
      const selfLbl = roster?.labels?.nodes?.[selfNode.node_ip]?.name?.trim()
      if (selfLbl && !isUuidLike(selfLbl)) return selfLbl
    }
    if (isFriendlyLabel(opts.activeProfile?.name)) {
      return opts.activeProfile!.name.trim()
    }
    if (selfNode?.hostname?.trim() && !isUuidLike(selfNode.hostname)) {
      return selfNode.hostname.trim()
    }
    if (isFriendlyLabel(opts.serverStatus?.host_id)) {
      return opts.serverStatus!.host_id!.trim()
    }
  }

  // 4. Roster node hostname
  if (key) {
    const node = nodes.find((n) => n.node_ip === key)
    if (node?.hostname?.trim() && !isUuidLike(node.hostname)) {
      return node.hostname.trim()
    }
  }

  if (opts.activeProfile?.name?.trim() && !isUuidLike(opts.activeProfile.name)) {
    return opts.activeProfile.name.trim()
  }

  return key && !isUuidLike(key) ? key : '本机'
}
