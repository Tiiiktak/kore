import { useCallback, useMemo, useState } from 'react'
import { toast } from 'sonner'
import { apiGet, kPost } from '@/lib/api'
import { buildNodes, emptyLabels, nodeName, type NodeView } from '@/lib/kore'
import { paneStore } from '@/lib/pane/store'
import { useRosterCtx } from '@/lib/roster-context'
import type { Session } from '@/lib/types'

// Track recently requested bare names per node so rapid consecutive clicks never collide
// even before the next roster scan arrives.
const pendingNamesByNode = new Map<string, Set<string>>()

function reserveTermName(nodeIp: string, prefix: string, sessions: Session[]): string {
  const taken = new Set<string>()
  for (const s of sessions) {
    if (s.node_ip !== nodeIp) continue
    taken.add(s.name)
    if (s.name.startsWith(prefix)) taken.add(s.name.slice(prefix.length))
  }
  const pending = pendingNamesByNode.get(nodeIp)
  if (pending) {
    for (const n of pending) taken.add(n)
  }
  let idx = 1
  while (taken.has(`term-${idx}`) || taken.has(`${prefix}term-${idx}`)) {
    idx += 1
  }
  const bare = `term-${idx}`
  let set = pendingNamesByNode.get(nodeIp)
  if (!set) {
    set = new Set<string>()
    pendingNamesByNode.set(nodeIp, set)
  }
  set.add(bare)
  setTimeout(() => {
    pendingNamesByNode.get(nodeIp)?.delete(bare)
  }, 20_000)
  return bare
}

interface StartJobResult {
  ok: boolean
  error?: string
  runtime?: string
  ephemeral?: boolean
  cwd?: string
}

async function waitForStartJob(jobId?: string): Promise<StartJobResult> {
  if (!jobId) return { ok: true }
  for (let i = 0; i < 60; i++) {
    await new Promise((r) => setTimeout(r, i < 10 ? 160 : 320))
    try {
      const j = await apiGet<{
        state?: string
        ok?: boolean
        error?: string
        result?: { runtime?: string; ephemeral?: boolean; cwd?: string }
      }>('/api/kore/job?id=' + encodeURIComponent(jobId))
      if (j.state === 'failed' || j.ok === false) {
        return { ok: false, error: j.error || '新建终端失败' }
      }
      if (j.state === 'done') {
        return {
          ok: true,
          runtime: j.result?.runtime,
          ephemeral: j.result?.ephemeral,
          cwd: j.result?.cwd,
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
  /** Defaults to true (ephemeral scratch terminal: zero tmux, hidden from sidebar, auto-killed on close). */
  ephemeral?: boolean
  /** When true, spawns the terminal as its own Workspace under the project instead of inside the active workspace. */
  asNewWorkspace?: boolean
}

/**
 * Spawns a brand-new independent Native PTY shell (zero tmux by default; gracefully falls back
 * to tmux on legacy remote nodes without /runtime) and opens it straight into the target pane/split.
 */
export function useQuickTerminal() {
  const { roster, refresh } = useRosterCtx()
  const [busy, setBusy] = useState(false)

  const prefix = roster?.prefix || 'kore-'
  const labels = roster?.labels || emptyLabels
  const nodes = useMemo<Record<string, NodeView>>(() => buildNodes(roster?.nodes || []), [roster])
  const sessions = useMemo(() => roster?.sessions || [], [roster])

  const resolveTarget = useCallback(
    (opts?: { contextSession?: Session | null; nodeIp?: string; cwd?: string }) => {
      const selfIp = Object.values(nodes).find((n) => n.self)?.ip || Object.keys(nodes)[0] || ''
      const nodeIp = opts?.nodeIp || opts?.contextSession?.node_ip || selfIp
      const ctxCwd =
        opts?.cwd ||
        (opts?.contextSession && opts.contextSession.node_ip === nodeIp
          ? opts.contextSession.live_cwd || opts.contextSession.cwd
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
    async (opts: QuickTerminalOpts): Promise<boolean> => {
      if (busy) return false
      const target = resolveTarget(opts)
      if (!target.nodeIp) {
        toast.error('暂无可用机器', { description: '请先添加或连接至少一台机器' })
        return false
      }

      const wantEphemeral = opts.ephemeral !== false
      const bareName = reserveTermName(target.nodeIp, prefix, sessions)
      const fullName = prefix + bareName
      setBusy(true)
      try {
        const launch = async (cwd: string) =>
          kPost<{ id?: string }>('start', {
            node_ip: target.nodeIp,
            name: bareName,
            cwd,
            role: '',
            provider: 'shell',
            runtime: 'native-pty',
            view: 'terminal',
            ephemeral: wantEphemeral,
          })

        let actualCwd = target.cwd
        let res: { id?: string }
        try {
          res = await launch(actualCwd)
        } catch (err) {
          const msg = (err as Error).message || ''
          // If the inherited cwd is outside node cwd_roots, cleanly fall back to ~.
          if (actualCwd !== '~' && msg.includes('cwd')) {
            actualCwd = '~'
            res = await launch('~')
          } else {
            throw err
          }
        }

        const waited = await waitForStartJob(res?.id)
        if (!waited.ok) {
          toast.error('新建终端失败', { description: waited.error || '未知原因' })
          return false
        }

        const effectiveRuntime = waited.runtime || 'native-pty'
        const effectiveEphemeral =
          effectiveRuntime === 'native-pty' ? (waited.ephemeral ?? wantEphemeral) : false

        paneStore.setMainMode('workbench')
        paneStore.protectSession(target.nodeIp, fullName, 20_000)
        const tabSpec = {
          kind: 'terminal' as const,
          node_ip: target.nodeIp,
          name: fullName,
          writable: true,
          label: bareName,
          node: target.nodeLabel,
          provider: 'shell',
          runtime: effectiveRuntime,
          ephemeral: effectiveEphemeral || undefined,
          cwd: waited.cwd || actualCwd,
        }
        if (opts.asNewWorkspace) {
          paneStore.createWorkspaceWithTab(tabSpec, {
            node_ip: target.nodeIp,
            cwd: waited.cwd || actualCwd,
          })
        } else {
          paneStore.openTab(tabSpec, {
            groupId: opts.groupId,
            split: opts.split,
            dedupe: false,
          })
        }
        refresh()
        setTimeout(() => refresh(), 1200)
        return true
      } catch (err) {
        toast.error('新建终端失败', { description: (err as Error).message })
        return false
      } finally {
        setBusy(false)
      }
    },
    [busy, prefix, sessions, resolveTarget, refresh],
  )

  return { busy, spawn, resolveTarget }
}
