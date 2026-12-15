import { useSyncExternalStore } from 'react'
import { kConfigGet, kConfigSet } from '@/lib/api'
import type { AgentProvider, SessionRuntime, SessionView } from '@/lib/chat/events'
import { clientRuntime } from '@/lib/runtime/client-runtime'

export interface AgentProfile {
  id: string
  name: string
  driver: AgentProvider
  binary: string
  args: string[]
  env: Record<string, string>
  default_runtime: SessionRuntime
  default_view: SessionView
  enabled: boolean
  builtin?: boolean
}

export const DEFAULT_AGENT_PROFILES: AgentProfile[] = [
  {
    id: 'claude',
    name: 'Claude Code',
    driver: 'claude',
    binary: 'claude',
    args: [],
    env: {},
    default_runtime: 'tmux',
    default_view: 'chat',
    enabled: true,
    builtin: true,
  },
  {
    id: 'agy',
    name: 'Antigravity',
    driver: 'agy',
    binary: 'agy',
    args: [],
    env: {},
    default_runtime: 'tmux',
    default_view: 'chat',
    enabled: true,
    builtin: true,
  },
  {
    id: 'codex',
    name: 'Codex',
    driver: 'codex',
    binary: 'codex',
    args: [],
    env: {},
    default_runtime: 'tmux',
    default_view: 'chat',
    enabled: true,
    builtin: true,
  },
  {
    id: 'shell',
    name: 'Shell',
    driver: 'shell',
    binary: '',
    args: [],
    env: {},
    default_runtime: 'native-pty',
    default_view: 'terminal',
    enabled: true,
    builtin: true,
  },
]

export const AGENT_PROFILE_PRESETS: Array<{
  label: string
  desc: string
  template: Omit<AgentProfile, 'id'>
}> = [
  {
    label: 'DUCX（自定义 Codex）',
    desc: 'Codex 驱动 · 自定义 ducx 路径、CODEX_HOME 与代理/凭据环境变量',
    template: {
      name: 'DUCX',
      driver: 'codex',
      binary: 'ducx',
      args: [],
      env: {},
      default_runtime: 'tmux',
      default_view: 'chat',
      enabled: true,
    },
  },
  {
    label: '自定义 Claude 实例',
    desc: 'Claude 驱动 · 独立二进制、CLAUDE_CONFIG_DIR 或代理环境变量',
    template: {
      name: 'Claude (自定义)',
      driver: 'claude',
      binary: 'claude',
      args: [],
      env: {},
      default_runtime: 'tmux',
      default_view: 'chat',
      enabled: true,
    },
  },
  {
    label: '自定义 AGY 实例',
    desc: 'AGY 驱动 · 支持 ACP 原生对话或 tmux 双模切换，可配独立代理',
    template: {
      name: 'AGY (自定义)',
      driver: 'agy',
      binary: 'agy',
      args: [],
      env: {},
      default_runtime: 'tmux',
      default_view: 'chat',
      enabled: true,
    },
  },
  {
    label: '自定义 Codex 实例',
    desc: 'Codex 驱动 · 支持 App-Server 原生对话或 tmux 终端切换',
    template: {
      name: 'Codex (自定义)',
      driver: 'codex',
      binary: 'codex',
      args: [],
      env: {},
      default_runtime: 'tmux',
      default_view: 'chat',
      enabled: true,
    },
  },
  {
    label: '通用 ACP Agent（OpenCode / Pi / Kiro 等）',
    desc: '通用 ACP 协议驱动 · 适配任意支持 Agent Client Protocol 的外部 CLI',
    template: {
      name: 'ACP Agent',
      driver: 'acp',
      binary: 'opencode',
      args: ['acp'],
      env: {},
      default_runtime: 'structured',
      default_view: 'chat',
      enabled: true,
    },
  },
  {
    label: '自定义 Shell / CLI',
    desc: '独立命令行环境 · 可指定启动命令与环境变量',
    template: {
      name: '自定义终端',
      driver: 'shell',
      binary: '',
      args: [],
      env: {},
      default_runtime: 'native-pty',
      default_view: 'terminal',
      enabled: true,
    },
  },
]

export const DRIVER_LABELS: Record<AgentProvider, string> = {
  claude: 'Claude 协议',
  agy: 'AGY / ACP 协议',
  codex: 'Codex 协议',
  acp: '通用 ACP 协议',
  shell: '纯终端 Shell',
}

let profilesCache: AgentProfile[] = DEFAULT_AGENT_PROFILES
let loadedFromServer = false
let loadingPromise: Promise<AgentProfile[]> | null = null
const listeners = new Set<() => void>()

function emit() {
  for (const fn of listeners) fn()
}

function normalizeProfiles(raw?: AgentProfile[] | null): AgentProfile[] {
  if (!Array.isArray(raw) || raw.length === 0) return DEFAULT_AGENT_PROFILES
  return raw.map((p) => ({
    id: String(p.id || '').trim() || 'custom',
    name: String(p.name || p.id || 'Agent').trim(),
    driver:
      p.driver === 'claude' ||
      p.driver === 'agy' ||
      p.driver === 'codex' ||
      p.driver === 'acp' ||
      p.driver === 'shell'
        ? p.driver
        : 'claude',
    binary: String(p.binary || '').trim(),
    args: Array.isArray(p.args) ? p.args.map((a) => String(a)).filter(Boolean) : [],
    env: p.env && typeof p.env === 'object' ? { ...p.env } : {},
    default_runtime:
      p.default_runtime === 'tmux' ||
      p.default_runtime === 'structured' ||
      p.default_runtime === 'native-pty'
        ? p.default_runtime
        : p.driver === 'shell'
          ? 'native-pty'
          : 'tmux',
    default_view:
      p.default_view === 'chat' || p.default_view === 'terminal'
        ? p.default_view
        : p.driver === 'shell'
          ? 'terminal'
          : 'chat',
    enabled: p.enabled !== false,
    builtin: Boolean(p.builtin),
  }))
}

export function loadAgentProfiles(force = false): Promise<AgentProfile[]> {
  if (loadedFromServer && !force) return Promise.resolve(profilesCache)
  if (loadingPromise && !force) return loadingPromise
  loadingPromise = kConfigGet()
    .then((res) => {
      loadedFromServer = true
      if (res?.config?.agent_profiles && res.config.agent_profiles.length > 0) {
        profilesCache = normalizeProfiles(res.config.agent_profiles)
      } else {
        profilesCache = DEFAULT_AGENT_PROFILES
      }
      clientRuntime.syncProfiles(profilesCache as unknown as Array<Record<string, unknown>>)
      emit()
      return profilesCache
    })
    .catch(() => profilesCache)
    .finally(() => {
      loadingPromise = null
    })
  return loadingPromise
}

export async function saveAgentProfiles(next: AgentProfile[]): Promise<AgentProfile[]> {
  const cleaned = normalizeProfiles(next)
  const cfg = await kConfigSet({ agent_profiles: cleaned })
  loadedFromServer = true
  profilesCache = normalizeProfiles(cfg.agent_profiles ?? cleaned)
  clientRuntime.syncProfiles(profilesCache as unknown as Array<Record<string, unknown>>)
  void clientRuntime.refreshCapabilities()
  emit()
  return profilesCache
}

export function getAgentProfiles(): AgentProfile[] {
  return profilesCache
}

function subscribe(cb: () => void) {
  listeners.add(cb)
  if (!loadedFromServer) void loadAgentProfiles()
  return () => {
    listeners.delete(cb)
  }
}

export function useAgentProfiles(): AgentProfile[] {
  return useSyncExternalStore(subscribe, getAgentProfiles, getAgentProfiles)
}
