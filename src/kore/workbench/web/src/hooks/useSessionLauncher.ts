// Unified session & terminal launcher consolidating useQuickTerminal, useSessionCreate,
// and QuickTerminalOverlay's job poller into ONE canonical `waitForJob` + creation service.
import { useCallback, useMemo, useState } from 'react'
import { toast } from 'sonner'
import { getAgentProfiles } from '@/lib/agents'
import { apiGet, kPost } from '@/lib/api'
import {
  buildNodes,
  effectiveSessionCwd,
  emptyLabels,
  nodeName,
  sessionDisplayTitle,
  sessionSupportsChatToggle,
  type NodeView,
} from '@/lib/kore'
import { paneStore } from '@/lib/pane/store'
import { useRosterCtx } from '@/lib/roster-context'
import { clientRuntime } from '@/lib/runtime/client-runtime'
import { defaultCwdGet, defaultNodeIpGet } from '@/lib/term/settings'
import type { Session } from '@/lib/types'

interface StartResp {
  ok?: boolean
  id?: string
  state?: string
  name?: string
  session?: string
  entity_id?: string
  node_ip?: string
  cwd?: string
  runtime?: string
  ephemeral?: boolean
  error?: string
  result?: {
    ok?: boolean
    error?: string
    name?: string
    session?: string
    node_ip?: string
    runtime?: string
    ephemeral?: boolean
    cwd?: string
    entity_id?: string
  }
}

export interface StartJobResult {
  ok: boolean
  error?: string
  name?: string
  node_ip?: string
  runtime?: string
  ephemeral?: boolean
  cwd?: string
}

export interface LaunchSessionOpts {
  /** Target node IP (defaults to contextSession -> defaultNodeIpGet() -> self node). */
  nodeIp?: string
  /** Target working directory (defaults to contextSession cwd -> defaultCwdGet() -> '~'). */
  cwd?: string
  /** Optional custom session name; leave empty for server atomic auto-mint (`t-<8hex>`). */
  name?: string
  /** Optional note/role. */
  role?: string
  /** Agent/shell provider (`'shell' | 'claude' | 'codex' | 'agy' | 'acp' | ...`). Defaults to `'shell'`. */
  provider?: string
  /** Runtime backend (`'native-pty' | 'tmux' | 'structured'`). Defaults to `'native-pty'`. */
  runtime?: string
  /** Initial view (`'terminal' | 'chat'`). */
  view?: 'terminal' | 'chat'
  /** Ephemeral scratch PTY (hidden from sidebar until promoted). Defaults to `false`. */
  ephemeral?: boolean
  /** Optional advanced agent profile & model flags. */
  profile_id?: string
  binary?: string
  extra_args?: string[]
  env?: Record<string, string>
  model?: string
  effort?: string
  runtime_mode?: string
  permission_mode?: string
  sandbox?: string
  service_tier?: string
  interaction_mode?: string
  resume_id?: string
  /** Contextual session for inheriting node/cwd when not explicitly provided. */
  contextSession?: Session | null
  /** Pane placement options. */
  groupId?: string
  split?: 'left' | 'right' | 'up' | 'down'
  asNewWorkspace?: boolean
  /** When false, creates and returns the session without opening a workbench pane (e.g. QuickTerminalOverlay). */
  openInPane?: boolean
  /** Suppress informational success toast (errors always toast). */
  silentToast?: boolean
}

export interface LaunchSessionResult {
  ok: boolean
  error?: string
  node_ip?: string
  name?: string
  cwd?: string
  runtime?: string
  ephemeral?: boolean
}

function mintFallbackAutoName(prefixHint = 't'): string {
  const bytes = new Uint8Array(4)
  if (typeof crypto !== 'undefined' && typeof crypto.getRandomValues === 'function') {
    crypto.getRandomValues(bytes)
  } else {
    for (let i = 0; i < 4; i++) bytes[i] = Math.floor(Math.random() * 256)
  }
  const hex = Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('')
  return `${prefixHint}-${hex}`
}

/** Single canonical background job poller for `/api/kore/job?id=...` (~45s budget). */
export async function waitForJob(jobId?: string, maxPolls = 168): Promise<StartJobResult> {
  if (!jobId) return { ok: true }
  for (let i = 0; i < maxPolls; i++) {
    await new Promise((r) => setTimeout(r, i < 10 ? 120 : 280))
    try {
      const j = await apiGet<StartResp>('/api/kore/job?id=' + encodeURIComponent(jobId))
      if (j.state === 'failed' || j.ok === false || j.result?.ok === false) {
        return { ok: false, error: j.error || j.result?.error || '新建会话失败' }
      }
      if (j.state === 'done') {
        return {
          ok: true,
          name: j.result?.name || j.result?.session || j.name || j.session,
          node_ip: j.result?.node_ip || j.node_ip,
          runtime: j.result?.runtime || j.runtime,
          ephemeral: j.result?.ephemeral ?? j.ephemeral,
          cwd: j.result?.cwd || j.cwd,
        }
      }
    } catch {
      /* transient poll error — keep polling */
    }
  }
  return { ok: false, error: '启动超时（仍在运行中），请稍后刷新查看或检查日志' }
}

// Module-level synchronous launch mutex & short auto-launch dedup guard so double-clicks,
// Enter+click form bounce, or concurrent hook instances NEVER spawn duplicate terminals!
let globalLaunchInFlight = false
let lastAutoLaunchAt = 0
let lastAutoLaunchKey = ''
const AUTO_LAUNCH_DEDUP_MS = 650

function mintRequestId(): string {
  if (typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function') {
    return crypto.randomUUID()
  }
  return `req-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`
}

export function useSessionLauncher() {
  const { roster } = useRosterCtx()
  const [busy, setBusy] = useState(false)

  const prefix = roster?.prefix || 'kore-'
  const labels = roster?.labels || emptyLabels
  const nodes = useMemo<Record<string, NodeView>>(() => buildNodes(roster?.nodes || []), [roster])
  const sessions = useMemo(() => roster?.sessions || [], [roster])

  const resolveTarget = useCallback(
    (opts?: { contextSession?: Session | null; nodeIp?: string; cwd?: string }) => {
      const selfIp = Object.values(nodes).find((n) => n.self)?.ip || Object.keys(nodes)[0] || ''
      const savedNodeIp = defaultNodeIpGet()
      const validSavedNodeIp = savedNodeIp && nodes[savedNodeIp] ? savedNodeIp : ''
      const nodeIp =
        (opts?.nodeIp || '').trim() ||
        opts?.contextSession?.node_ip ||
        validSavedNodeIp ||
        selfIp
      const savedCwd = defaultCwdGet()
      const ctxCwd =
        (opts?.cwd || '').trim() ||
        (opts?.contextSession && opts.contextSession.node_ip === nodeIp
          ? effectiveSessionCwd(opts.contextSession)
          : '') ||
        savedCwd ||
        '~'
      const cwdBase =
        ctxCwd && ctxCwd !== '~' ? ctxCwd.replace(/\/+$/, '').split('/').pop() || ctxCwd : '~'
      return {
        nodeIp,
        nodeLabel: nodeIp ? nodeName(nodeIp, nodes, labels) : '',
        cwd: ctxCwd,
        cwdBase,
      }
    },
    [nodes, labels],
  )

  const launch = useCallback(
    async (opts: LaunchSessionOpts = {}): Promise<LaunchSessionResult> => {
      if (busy || globalLaunchInFlight) return { ok: false, error: '正在启动中' }
      const target = resolveTarget(opts)
      const provider = (opts.provider || 'shell').trim() || 'shell'
      const profiles = getAgentProfiles()
      const matchedProfile =
        (opts.profile_id ? profiles.find((p) => p.id === opts.profile_id) : undefined) ||
        profiles.find((p) => p.driver === provider)
      const rawRuntime =
        opts.runtime ||
        matchedProfile?.default_runtime ||
        (provider === 'shell' ? 'native-pty' : 'tmux')
      const runtime =
        provider === 'shell' && rawRuntime === 'structured' ? 'native-pty' : rawRuntime
      const view: 'terminal' | 'chat' =
        opts.view ||
        (runtime === 'structured'
          ? 'chat'
          : provider !== 'shell' && matchedProfile?.default_view === 'chat'
            ? 'chat'
            : 'terminal')
      const wantEphemeral = runtime === 'native-pty' && opts.ephemeral === true
      const customName = (opts.name || '').trim()

      const dedupKey = `${target.nodeIp}|${target.cwd}|${provider}|${runtime}|${wantEphemeral}`
      const nowMs = Date.now()
      if (!customName && dedupKey === lastAutoLaunchKey && nowMs - lastAutoLaunchAt < AUTO_LAUNCH_DEDUP_MS) {
        return { ok: false, error: '请勿重复点击' }
      }

      if (!target.nodeIp) {
        toast.error('暂无可用机器', { description: '请先添加或连接至少一台机器' })
        return { ok: false, error: '暂无可用机器' }
      }

      if (customName) {
        const expectedFull =
          prefix && customName.startsWith(prefix) ? customName : prefix + customName
        if (sessions.some((s) => s.node_ip === target.nodeIp && s.name === expectedFull)) {
          toast.error('这个会话名已存在', { description: expectedFull })
          return { ok: false, error: '这个会话名已存在' }
        }
      }

      globalLaunchInFlight = true
      setBusy(true)
      const clientRequestId = mintRequestId()
      try {
        const sendStart = async (cwd: string, name: string) => {
          const payload: Record<string, unknown> = {
            node_ip: target.nodeIp,
            name,
            cwd,
            role: (opts.role || '').trim(),
            provider,
            runtime,
            view,
            client_request_id: clientRequestId,
          }
          if (runtime === 'native-pty') {
            payload.ephemeral = wantEphemeral
          }
          if (opts.profile_id) payload.profile_id = opts.profile_id
          if (opts.binary) payload.binary = opts.binary
          if (opts.extra_args && opts.extra_args.length > 0) payload.extra_args = opts.extra_args
          if (opts.env && Object.keys(opts.env).length > 0) payload.env = opts.env
          if (opts.model) payload.model = opts.model
          if (opts.effort) payload.effort = opts.effort
          if (opts.runtime_mode) payload.runtime_mode = opts.runtime_mode
          if (opts.permission_mode) payload.permission_mode = opts.permission_mode
          if (opts.sandbox) payload.sandbox = opts.sandbox
          if (opts.service_tier) payload.service_tier = opts.service_tier
          if (opts.interaction_mode) payload.interaction_mode = opts.interaction_mode
          if (opts.resume_id) payload.resume_id = opts.resume_id
          return kPost<StartResp>('start', payload)
        }

        let actualCwd = target.cwd
        let requestedName = customName
        let res: StartResp
        try {
          res = await sendStart(actualCwd, requestedName)
        } catch (err) {
          const msg = ((err as Error).message || '').toLowerCase()
          if (actualCwd !== '~' && msg.includes('cwd')) {
            actualCwd = '~'
            res = await sendStart('~', requestedName)
          } else if (!requestedName && (msg.includes('name') || msg.includes('confirm'))) {
            // Graceful fallback for older servers that don't yet auto-mint empty `name`
            requestedName = mintFallbackAutoName(wantEphemeral ? 'quick' : 't')
            res = await sendStart(actualCwd, requestedName)
          } else {
            throw err
          }
        }

        const directName = res.name || res.session || res.result?.name || res.result?.session
        let waited: StartJobResult
        if (res.state === 'done' && directName) {
          waited = {
            ok: true,
            name: directName,
            node_ip: res.node_ip || res.result?.node_ip,
            runtime: res.runtime || res.result?.runtime,
            ephemeral: res.ephemeral ?? res.result?.ephemeral,
            cwd: res.cwd || res.result?.cwd,
          }
        } else {
          waited = await waitForJob(res?.id)
        }

        if (!waited.ok) {
          toast.error('新建会话失败', { description: waited.error || '未知原因' })
          return { ok: false, error: waited.error || '新建会话失败' }
        }

        const resolvedNodeIp = waited.node_ip || res.node_ip || target.nodeIp
        const rawReturnedName = waited.name || directName || requestedName
        if (!rawReturnedName) {
          toast.error('新建会话失败', { description: '服务端未返回会话标识' })
          return { ok: false, error: '服务端未返回会话标识' }
        }

        const fullName =
          prefix && rawReturnedName.startsWith(prefix) ? rawReturnedName : prefix + rawReturnedName
        const effectiveRuntime = waited.runtime || res.runtime || runtime
        const effectiveEphemeral =
          effectiveRuntime === 'native-pty' ? (waited.ephemeral ?? wantEphemeral) : false
        const finalCwd = waited.cwd || res.cwd || actualCwd || '~'

        paneStore.protectSession(resolvedNodeIp, fullName, 20_000)

        if (opts.openInPane !== false) {
          const displayLabel = customName
            ? customName
            : sessionDisplayTitle({
                name: fullName,
                live_cwd: finalCwd,
                cwd: finalCwd,
                provider,
                detected_provider: provider,
                fg_process: provider === 'shell' ? 'shell' : provider,
              })
          const resolvedNodeLabel = nodeName(resolvedNodeIp, nodes, labels) || target.nodeLabel
          const openKind: 'chat' | 'terminal' =
            effectiveRuntime === 'structured'
              ? 'chat'
              : view === 'chat' && provider !== 'shell'
                ? 'chat'
                : 'terminal'
          const chatCapable = sessionSupportsChatToggle(
            { runtime: effectiveRuntime, provider, detected_provider: provider },
            provider,
          )

          paneStore.setMainMode('workbench')
          const tabSpec =
            openKind === 'chat'
              ? {
                  kind: 'chat' as const,
                  node_ip: resolvedNodeIp,
                  name: fullName,
                  writable: true,
                  label: displayLabel,
                  node: resolvedNodeLabel,
                  provider,
                  runtime: effectiveRuntime,
                  chatCapable,
                  cwd: finalCwd,
                }
              : {
                  kind: 'terminal' as const,
                  node_ip: resolvedNodeIp,
                  name: fullName,
                  writable: true,
                  label: displayLabel,
                  node: resolvedNodeLabel,
                  provider,
                  runtime: effectiveRuntime,
                  chatCapable,
                  ephemeral: effectiveEphemeral || undefined,
                  cwd: finalCwd,
                }

          if (opts.asNewWorkspace) {
            paneStore.createWorkspaceWithTab(tabSpec, {
              node_ip: resolvedNodeIp,
              cwd: finalCwd,
            })
          } else {
            paneStore.openTab(tabSpec, {
              groupId: opts.groupId,
              split: opts.split,
              dedupe: false,
            })
          }
        }

        if (!opts.silentToast && provider !== 'shell') {
          toast('已新建会话', {
            description:
              effectiveRuntime === 'structured'
                ? `${fullName} · 原生对话会话已创建`
                : `${fullName} · 已启动 ${provider}`,
          })
        }

        // Force-refresh cluster roster (?force=1) immediately so the newly launched
        // session appears in the sidebar without waiting for the 20s cache TTL.
        void clientRuntime.refresh(true)
        setTimeout(() => void clientRuntime.refresh(true), 400)
        setTimeout(() => void clientRuntime.refresh(true), 1200)
        if (!customName) {
          lastAutoLaunchAt = Date.now()
          lastAutoLaunchKey = dedupKey
        }
        return {
          ok: true,
          node_ip: resolvedNodeIp,
          name: fullName,
          cwd: finalCwd,
          runtime: effectiveRuntime,
          ephemeral: effectiveEphemeral,
        }
      } catch (err) {
        const message = (err as Error).message || '未知错误'
        toast.error('新建会话失败', { description: message })
        return { ok: false, error: message }
      } finally {
        globalLaunchInFlight = false
        setBusy(false)
      }
    },
    [busy, prefix, nodes, labels, sessions, resolveTarget],
  )

  return { busy, launch, resolveTarget }
}
