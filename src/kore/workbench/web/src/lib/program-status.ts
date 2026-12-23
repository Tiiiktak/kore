// Pure DOM-free OSC 7501 `program_status` -> `ActivityRecord[]` extractor.

import type { ActivityRecord, ActivityState } from './term/binary-wire'
import type { Session } from './types'

export const PROGRAM_STATUS_PRIORITY: Record<ActivityState, number> = {
  blocked: 100,
  error: 80,
  done: 60,
  working: 40,
  idle: 10,
}

export function extractProgramStatusRecords(sessions: Session[]): ActivityRecord[] {
  const out: ActivityRecord[] = []
  for (const s of sessions) {
    const ps = s.program_status
    if (!ps || !Array.isArray(ps.records) || ps.records.length === 0) continue
    const sessionKey = `${s.node_ip}/${s.name}`
    for (const r of ps.records) {
      const rawState = String(r.state || ps.activity || 'idle').toLowerCase()
      const state: ActivityState =
        rawState === 'blocked' || rawState === 'waiting'
          ? 'blocked'
          : rawState === 'error'
            ? 'error'
            : rawState === 'done'
              ? 'done'
              : rawState === 'working' || rawState === 'busy'
                ? 'working'
                : 'idle'
      if (state === 'idle' && !r.title && !r.msg) continue
      const kind =
        r.kind === 'permission' || r.kind === 'question' || r.kind === 'auth' ? r.kind : ''
      out.push({
        session_key: sessionKey,
        node_ip: s.node_ip,
        name: s.name,
        id: r.id || 'default',
        state,
        kind,
        progress: typeof r.progress === 'number' ? r.progress : null,
        app: r.app || s.detected_provider || s.provider || '',
        title: r.title || '',
        msg: r.msg || '',
        priority:
          typeof r.priority === 'number' ? r.priority : (PROGRAM_STATUS_PRIORITY[state] ?? 10),
        updated_at: typeof r.updated_at === 'number' ? r.updated_at : (s.state_since ?? 0),
      })
    }
  }
  return out
}
