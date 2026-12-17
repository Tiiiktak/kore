// Thin compatibility wrapper around the unified `useSessionLauncher` hook.
import { useEffect, useMemo, useRef, useState } from 'react'
import { useSessionLauncher } from '@/hooks/useSessionLauncher'
import { useRosterCtx } from '@/lib/roster-context'
import type { Session } from '@/lib/types'

export interface SessionCreateOpts {
  provider?: string
  runtime?: string
  view?: string
  resume_id?: string
  binary?: string
  extra_args?: string[]
  env?: Record<string, string>
  model?: string
  effort?: string
  runtime_mode?: string
  interaction_mode?: string
  profile_id?: string
}

export function useSessionCreate(onAppeared?: (s: Session) => void) {
  const { roster } = useRosterCtx()
  const launcher = useSessionLauncher()
  const rows = useMemo(() => roster?.sessions || [], [roster])
  const [pending, setPending] = useState<{ node_ip: string; full: string; bare: string } | null>(
    null,
  )
  const appeared = useRef(onAppeared)
  useEffect(() => {
    appeared.current = onAppeared
  }, [onAppeared])

  useEffect(() => {
    if (!pending) return
    const hit = rows.find(
      (s) => s.node_ip === pending.node_ip && (s.name === pending.full || s.name === pending.bare),
    )
    if (!hit) return
    setPending(null)
    appeared.current?.(hit)
  }, [rows, pending])

  const run = async (
    node_ip: string,
    name: string,
    cwd: string,
    role = '',
    opts?: SessionCreateOpts,
  ): Promise<boolean> => {
    const res = await launcher.launch({
      nodeIp: node_ip,
      name: name.trim(),
      cwd: cwd.trim() || undefined,
      role,
      provider: opts?.provider || 'shell',
      runtime: opts?.runtime || 'native-pty',
      view: opts?.view === 'chat' ? 'chat' : 'terminal',
      resume_id: opts?.resume_id,
      binary: opts?.binary,
      extra_args: opts?.extra_args,
      env: opts?.env,
      model: opts?.model,
      effort: opts?.effort,
      runtime_mode: opts?.runtime_mode,
      interaction_mode: opts?.interaction_mode,
      profile_id: opts?.profile_id,
      openInPane: !onAppeared,
    })
    if (res.ok && onAppeared && res.node_ip && res.name) {
      setPending({ node_ip: res.node_ip, full: res.name, bare: name.trim() || res.name })
    }
    return res.ok
  }

  return { pending, run }
}
