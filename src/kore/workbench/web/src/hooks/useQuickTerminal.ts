import { useCallback, useMemo, useState } from 'react'
import { toast } from 'sonner'
import { apiGet, kPost } from '@/lib/api'
import {
  buildNodes,
  effectiveSessionCwd,
  emptyLabels,
  nodeName,
  sessionDisplayTitle,
  type NodeView,
} from '@/lib/kore'
import { paneStore } from '@/lib/pane/store'
import { useRosterCtx } from '@/lib/roster-context'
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
    name?: string
    session?: string
    node_ip?: string
    runtime?: string
    ephemeral?: boolean
    cwd?: string
    entity_id?: string
  }
}

interface StartJobResult {
  ok: boolean
  error?: string
  name?: string
  node_ip?: string
  runtime?: string
  ephemeral?: boolean
  cwd?: string
}

function mintFallbackAutoName(): string {
  const bytes = new Uint8Array(4)
  if (typeof crypto !== 'undefined' && typeof crypto.getRandomValues === 'function') {
    crypto.getRandomValues(bytes)
  } else {
    for (let i = 0; i < 4; i++) bytes[i] = Math.floor(Math.random() * 256)
  }
  const hex = Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('')
  return `t-${hex}`
}

async function waitForStartJob(jobId?: string): Promise<StartJobResult> {
  if (!jobId) return { ok: true }
  for (let i = 0; i < 60; i++) {
    await new Promise((r) => setTimeout(r, i < 10 ? 120 : 280))
    try {
      const j = await apiGet<StartResp>('/api/kore/job?id=' + encodeURIComponent(jobId))
      if (j.state === 'failed' || j.ok === false) {
        return { ok: false, error: j.error || '新建终端失败' }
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
  return { ok: true }
}

export interface QuickTerminalOpts {
  groupId?: string
  split?: 'left' | 'right' | 'up' | 'down'
  contextSession?: Session | null
  nodeIp?: string
  cwd?: string
  /** Defaults to false (REX-style first-class persistent native-pty terminal grouped by live project CWD). */
  ephemeral?: boolean
  /** When true, spawns the terminal as its own Workspace under the project instead of inside the active workspace. */
  asNewWorkspace?: boolean
}

/**
 * REX-style zero-friction Native PTY terminal launcher:
 * Sends `runtime: 'native-pty'`, `provider: 'shell'`, `name: ''` so the server atomically
 * mints an internal `t-<8hex>` ID (zero `term-N` guessing, zero name/mode prompt) and
 * opens the terminal immediately in the target pane or project workspace.
 */
export function useQuickTerminal() {
  const { roster, refresh } = useRosterCtx()
  const [busy, setBusy] = useState(false)

  const prefix = roster?.prefix || 'kore-'
  const labels = roster?.labels || emptyLabels
  const nodes = useMemo<Record<string, NodeView>>(() => buildNodes(roster?.nodes || []), [roster])

  const resolveTarget = useCallback(
    (opts?: { contextSession?: Session | null; nodeIp?: string; cwd?: string }) => {
      const selfIp = Object.values(nodes).find((n) => n.self)?.ip || Object.keys(nodes)[0] || ''
      const nodeIp = (opts?.nodeIp || '').trim() || opts?.contextSession?.node_ip || selfIp
      const ctxCwd =
        (opts?.cwd || '').trim() ||
        (opts?.contextSession && opts.contextSession.node_ip === nodeIp
          ? effectiveSessionCwd(opts.contextSession)
          : '') ||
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

  const spawn = useCallback(
    async (opts: QuickTerminalOpts = {}): Promise<boolean> => {
      if (busy) return false
      const target = resolveTarget(opts)
      const wantEphemeral = opts.ephemeral === true
      setBusy(true)
      try {
        const launch = async (cwd: string, name: string) =>
          kPost<StartResp>('start', {
            node_ip: target.nodeIp,
            name,
            cwd,
            role: '',
            provider: 'shell',
            runtime: 'native-pty',
            view: 'terminal',
            ephemeral: wantEphemeral,
          })

        let actualCwd = target.cwd
        let requestedName = ''
        let res: StartResp
        try {
          res = await launch(actualCwd, requestedName)
        } catch (err) {
          const msg = ((err as Error).message || '').toLowerCase()
          if (actualCwd !== '~' && msg.includes('cwd')) {
            actualCwd = '~'
            res = await launch('~', requestedName)
          } else if (msg.includes('name') || msg.includes('confirm')) {
            // Graceful fallback for older servers that don't yet auto-mint empty `name`
            requestedName = mintFallbackAutoName()
            res = await launch(actualCwd, requestedName)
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
          waited = await waitForStartJob(res?.id)
        }

        if (!waited.ok) {
          toast.error('新建终端失败', { description: waited.error || '未知原因' })
          return false
        }

        const resolvedNodeIp = waited.node_ip || res.node_ip || target.nodeIp
        if (!resolvedNodeIp) {
          toast.error('暂无可用机器', { description: '请先添加或连接至少一台机器' })
          return false
        }

        const rawReturnedName = waited.name || directName || requestedName
        if (!rawReturnedName) {
          toast.error('新建终端失败', { description: '服务端未返回会话标识' })
          return false
        }
        const fullName =
          prefix && rawReturnedName.startsWith(prefix) ? rawReturnedName : prefix + rawReturnedName
        const effectiveRuntime = waited.runtime || res.runtime || 'native-pty'
        const effectiveEphemeral =
          effectiveRuntime === 'native-pty' ? (waited.ephemeral ?? wantEphemeral) : false
        const finalCwd = waited.cwd || res.cwd || actualCwd || '~'
        const displayLabel = sessionDisplayTitle({
          name: fullName,
          live_cwd: finalCwd,
          cwd: finalCwd,
          provider: 'shell',
          detected_provider: 'shell',
          fg_process: 'shell',
        })
        const resolvedNodeLabel = nodeName(resolvedNodeIp, nodes, labels) || target.nodeLabel

        paneStore.setMainMode('workbench')
        paneStore.protectSession(resolvedNodeIp, fullName, 20_000)
        const tabSpec = {
          kind: 'terminal' as const,
          node_ip: resolvedNodeIp,
          name: fullName,
          writable: true,
          label: displayLabel,
          node: resolvedNodeLabel,
          provider: 'shell',
          runtime: effectiveRuntime,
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
        refresh()
        setTimeout(() => refresh(), 900)
        return true
      } catch (err) {
        toast.error('新建终端失败', { description: (err as Error).message })
        return false
      } finally {
        setBusy(false)
      }
    },
    [busy, prefix, nodes, labels, resolveTarget, refresh],
  )

  return { busy, spawn, resolveTarget }
}
