// Thin compatibility wrapper around the unified `useSessionLauncher` hook.
import { useCallback } from 'react'
import { useSessionLauncher, type LaunchSessionOpts } from '@/hooks/useSessionLauncher'
import type { Session } from '@/lib/types'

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

export function useQuickTerminal() {
  const launcher = useSessionLauncher()

  const spawn = useCallback(
    async (opts: QuickTerminalOpts = {}): Promise<boolean> => {
      const launchOpts: LaunchSessionOpts = {
        groupId: opts.groupId,
        split: opts.split,
        contextSession: opts.contextSession,
        nodeIp: opts.nodeIp,
        cwd: opts.cwd,
        provider: 'shell',
        runtime: 'native-pty',
        view: 'terminal',
        ephemeral: opts.ephemeral === true,
        asNewWorkspace: opts.asNewWorkspace,
        silentToast: true,
      }
      const res = await launcher.launch(launchOpts)
      return res.ok
    },
    [launcher],
  )

  return { busy: launcher.busy, spawn, resolveTarget: launcher.resolveTarget }
}
