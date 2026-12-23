// REX-45: Cross-host Activity Mode store, 4-state x 4-channel notification matrix,
// Favicon badge updater, Web Notifications click-to-jump, Mute Tab, Mark as Unread (⌥⌘U),
// and 7-sound Web Audio + `kore:notify-sound` dispatcher.

import { useEffect, useRef, useSyncExternalStore } from 'react'
import {
  kActivityAction,
  type ActivityRecord,
  type ActivityState,
} from '@/lib/api'
import {
  STATE_LABEL,
  buildNodes,
  emptyLabels,
  nodeName,
  sessKey,
  sessName,
} from '@/lib/kore'
import { useRosterCtx } from '@/lib/roster-context'
import { effectiveState } from '@/lib/seen'
import { initAudioBridge } from '@/lib/term/audio-bridge'
import { soundVolumeGet } from '@/lib/term/settings'
import { extractProgramStatusRecords } from '@/lib/program-status'
export { extractProgramStatusRecords }
import type { Labels, Session } from '@/lib/types'
import type { NodeView } from '@/lib/kore'

// Ensure the 7-sound Web Audio listener is active on `kore:notify-sound` even before a terminal mounts.
initAudioBridge()

export type NotifySoundName =
  | 'attention'
  | 'warning'
  | 'error'
  | 'success'
  | 'ready'
  | 'loading'
  | 'tap'
  | 'none'

export type ToastAnchor =
  | 'top-left'
  | 'top-center'
  | 'top-right'
  | 'bottom-left'
  | 'bottom-center'
  | 'bottom-right'

export type NotifiableState = 'working' | 'blocked' | 'error' | 'done'

export interface StateNotifyChannels {
  tabBadge: boolean
  webNotify: boolean
  faviconBadge: boolean
  sound: NotifySoundName
}

export interface ActivityNotifyMatrix {
  working: StateNotifyChannels
  blocked: StateNotifyChannels
  error: StateNotifyChannels
  done: StateNotifyChannels
  animateBlockedTabs: boolean
  toastAnchor: ToastAnchor
  askBeforeClosingBusy: boolean
}

export const ACTIVITY_PRIORITY: Record<ActivityState, number> = {
  blocked: 100,
  error: 80,
  done: 60,
  working: 40,
  idle: 10,
}

export const ALL_NOTIFY_SOUNDS: Array<{ id: NotifySoundName; label: string }> = [
  { id: 'none', label: '静音' },
  { id: 'attention', label: 'Attention' },
  { id: 'warning', label: 'Warning' },
  { id: 'error', label: 'Error' },
  { id: 'success', label: 'Success' },
  { id: 'ready', label: 'Ready' },
  { id: 'loading', label: 'Loading' },
  { id: 'tap', label: 'Tap' },
]

const MATRIX_STORAGE_KEY = 'kore.activity.matrix.v1'
const MUTED_STORAGE_KEY = 'kore.activity.muted.v1'
const UNREAD_STORAGE_KEY = 'kore.activity.unread.v1'

const DEFAULT_MATRIX: ActivityNotifyMatrix = {
  working: { tabBadge: true, webNotify: false, faviconBadge: false, sound: 'none' },
  blocked: { tabBadge: true, webNotify: true, faviconBadge: true, sound: 'attention' },
  error: { tabBadge: true, webNotify: true, faviconBadge: true, sound: 'error' },
  done: { tabBadge: true, webNotify: false, faviconBadge: true, sound: 'success' },
  animateBlockedTabs: true,
  toastAnchor: 'bottom-right',
  askBeforeClosingBusy: true,
}

function loadJson<T>(key: string, fallback: T): T {
  try {
    const raw = localStorage.getItem(key)
    if (!raw) return fallback
    return JSON.parse(raw) as T
  } catch {
    return fallback
  }
}

function saveJson(key: string, val: unknown): void {
  try {
    localStorage.setItem(key, JSON.stringify(val))
  } catch {
    /* ignore */
  }
}

function loadMatrix(): ActivityNotifyMatrix {
  const raw = loadJson<Partial<ActivityNotifyMatrix>>(MATRIX_STORAGE_KEY, {})
  return {
    working: { ...DEFAULT_MATRIX.working, ...(raw.working || {}) },
    blocked: { ...DEFAULT_MATRIX.blocked, ...(raw.blocked || {}) },
    error: { ...DEFAULT_MATRIX.error, ...(raw.error || {}) },
    done: { ...DEFAULT_MATRIX.done, ...(raw.done || {}) },
    animateBlockedTabs: raw.animateBlockedTabs ?? DEFAULT_MATRIX.animateBlockedTabs,
    toastAnchor: raw.toastAnchor ?? DEFAULT_MATRIX.toastAnchor,
    askBeforeClosingBusy: raw.askBeforeClosingBusy ?? DEFAULT_MATRIX.askBeforeClosingBusy,
  }
}

export interface ActivitySnapshot {
  version: number
  records: ActivityRecord[]
  bySession: Record<string, ActivityRecord[]>
  mutedSessions: string[]
  unreadSessions: string[]
  matrix: ActivityNotifyMatrix
  attentionCount: number
}

let version = 0
let matrix: ActivityNotifyMatrix = loadMatrix()
let mutedSet = new Set<string>(loadJson<string[]>(MUTED_STORAGE_KEY, []))
let unreadSet = new Set<string>(loadJson<string[]>(UNREAD_STORAGE_KEY, []))
const recordsBySession = new Map<string, ActivityRecord[]>()
const seenNotifyStamp = new Map<string, string>()
const listeners = new Set<() => void>()
let jumpHandler: ((sessionKey: string) => void) | null = null

export function triggerActivitySound(sound: NotifySoundName, volumeOverride?: number): void {
  if (sound === 'none' || typeof window === 'undefined') return
  const volume = volumeOverride ?? soundVolumeGet()
  // Dispatch to audio-bridge (`initAudioBridge()` initialized above)
  window.dispatchEvent(new CustomEvent('kore:notify-sound', { detail: { sound, volume } }))
}

// Dynamic Favicon badge renderer
let originalFaviconHref: string | null = null
let lastBadgeCount = -1

function updateFaviconBadge(count: number): void {
  if (typeof document === 'undefined' || count === lastBadgeCount) return
  lastBadgeCount = count
  let link = document.querySelector<HTMLLinkElement>('link[rel~="icon"]')
  if (!link) {
    link = document.createElement('link')
    link.rel = 'icon'
    document.head.appendChild(link)
  }
  if (originalFaviconHref === null) {
    originalFaviconHref = link.href || ''
  }
  if (count <= 0) {
    if (originalFaviconHref) link.href = originalFaviconHref
    return
  }
  const label = count > 9 ? '9+' : String(count)
  const svg = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><rect width="32" height="32" rx="8" fill="#111114"/><circle cx="16" cy="16" r="12" fill="#e0a080"/><text x="16" y="21" text-anchor="middle" font-family="ui-monospace,monospace" font-size="14" font-weight="700" fill="#111114">${label}</text></svg>`
  link.href = `data:image/svg+xml,${encodeURIComponent(svg)}`
}

function applyToastAnchorAttr(): void {
  if (typeof document === 'undefined') return
  document.documentElement.dataset.toastAnchor = matrix.toastAnchor
}
applyToastAnchorAttr()

export function sortActivityRecords(records: ActivityRecord[]): ActivityRecord[] {
  return [...records].sort((a, b) => {
    const pa = a.priority ?? ACTIVITY_PRIORITY[a.state] ?? 10
    const pb = b.priority ?? ACTIVITY_PRIORITY[b.state] ?? 10
    if (pa !== pb) return pb - pa
    return (b.updated_at || 0) - (a.updated_at || 0)
  })
}

function computeSnapshot(): ActivitySnapshot {
  const flat: ActivityRecord[] = []
  const bySession: Record<string, ActivityRecord[]> = {}
  for (const [key, list] of recordsBySession.entries()) {
    const sorted = sortActivityRecords(list)
    bySession[key] = sorted
    for (const r of sorted) flat.push(r)
  }
  const sortedAll = sortActivityRecords(flat)

  // Compute attention count for favicon badge & Activity pill (honors all 4 states incl. working)
  let attention = 0
  const countedSessions = new Set<string>()
  for (const r of sortedAll) {
    if (mutedSet.has(r.session_key)) continue
    if (r.state === 'idle') continue
    const cfg = matrix[r.state as NotifiableState]
    if (cfg?.faviconBadge) {
      countedSessions.add(r.session_key)
    }
  }
  for (const sk of unreadSet) {
    if (!mutedSet.has(sk)) countedSessions.add(sk)
  }
  attention = countedSessions.size
  updateFaviconBadge(attention)

  return {
    version,
    records: sortedAll,
    bySession,
    mutedSessions: Array.from(mutedSet),
    unreadSessions: Array.from(unreadSet),
    matrix,
    attentionCount: attention,
  }
}

let cachedSnapshot: ActivitySnapshot = computeSnapshot()

function emit(): void {
  version++
  cachedSnapshot = computeSnapshot()
  for (const fn of listeners) fn()
}

function maybeNotifyRecord(rec: ActivityRecord): void {
  if (mutedSet.has(rec.session_key)) return
  if (rec.state === 'idle') return
  const cfg = matrix[rec.state as NotifiableState]
  if (!cfg) return
  const stamp = `${rec.state}:${rec.id}:${rec.title || ''}:${rec.msg || ''}`
  if (seenNotifyStamp.get(rec.session_key) === stamp) return
  seenNotifyStamp.set(rec.session_key, stamp)

  if (cfg.sound && cfg.sound !== 'none') {
    triggerActivitySound(cfg.sound)
  }
  if (
    cfg.webNotify &&
    typeof window !== 'undefined' &&
    'Notification' in window &&
    window.isSecureContext &&
    Notification.permission === 'granted'
  ) {
    try {
      const title = `${rec.app ? `[${rec.app}] ` : ''}${rec.title || rec.name}`
      const body = rec.msg || `状态变更：${rec.state}`
      const n = new Notification(title, { body, tag: `kore-act:${rec.session_key}` })
      n.onclick = () => {
        try {
          window.focus()
        } catch {
          /* ignore */
        }
        if (jumpHandler) {
          jumpHandler(rec.session_key)
        } else {
          window.dispatchEvent(
            new CustomEvent('kore:jump-to-session', { detail: { sessionKey: rec.session_key } }),
          )
        }
        n.close()
      }
    } catch {
      /* ignore notification failure */
    }
  }
}

export interface BusyCloseItem {
  sessionKey: string
  nodeIp: string
  name: string
  label: string
  state: ActivityState | 'unread'
  app?: string
  summary?: string
}

export const activityStore = {
  subscribe(fn: () => void): () => void {
    listeners.add(fn)
    return () => listeners.delete(fn)
  },

  getSnapshot(): ActivitySnapshot {
    return cachedSnapshot
  },

  setJumpHandler(fn: (sessionKey: string) => void): void {
    jumpHandler = fn
  },

  ingestSessionRecords(sessionKey: string, records: ActivityRecord[], notify = true): void {
    const clean = records.map((r) => ({
      ...r,
      session_key: r.session_key || sessionKey,
      priority: r.priority ?? ACTIVITY_PRIORITY[r.state] ?? 10,
      updated_at: r.updated_at || Date.now() / 1000,
    }))
    if (clean.length === 0) {
      recordsBySession.delete(sessionKey)
    } else {
      recordsBySession.set(sessionKey, clean)
      if (notify) {
        const top = sortActivityRecords(clean)[0]
        if (top && top.state !== 'idle') {
          maybeNotifyRecord(top)
        }
      }
    }
    emit()
  },

  ingestBulk(records: ActivityRecord[], notify = false): void {
    const grouped = new Map<string, ActivityRecord[]>()
    for (const r of records) {
      const key = r.session_key || `${r.node_ip}/${r.name}`
      let arr = grouped.get(key)
      if (!arr) grouped.set(key, (arr = []))
      arr.push({
        ...r,
        session_key: key,
        priority: r.priority ?? ACTIVITY_PRIORITY[r.state] ?? 10,
      })
    }
    recordsBySession.clear()
    for (const [k, arr] of grouped) {
      recordsBySession.set(k, arr)
      if (notify) {
        const top = sortActivityRecords(arr)[0]
        if (top && top.state !== 'idle') {
          maybeNotifyRecord(top)
        }
      }
    }
    emit()
  },

  shouldShowTabBadge(state: ActivityState | string | undefined): boolean {
    if (!state) return false
    const mapped: NotifiableState | null =
      state === 'waiting' || state === 'blocked'
        ? 'blocked'
        : state === 'dead' || state === 'error'
          ? 'error'
          : state === 'done'
            ? 'done'
            : state === 'busy' || state === 'working'
              ? 'working'
              : null
    if (!mapped) return false
    return Boolean(matrix[mapped]?.tabBadge)
  },

  topRecordForSession(sessionKey: string): ActivityRecord | null {
    const list = cachedSnapshot.bySession[sessionKey]
    return list && list.length > 0 ? list[0] : null
  },

  isMuted(sessionKey: string): boolean {
    return mutedSet.has(sessionKey)
  },

  toggleMute(sessionKey: string): boolean {
    if (mutedSet.has(sessionKey)) {
      mutedSet.delete(sessionKey)
    } else {
      mutedSet.add(sessionKey)
    }
    const nowMuted = mutedSet.has(sessionKey)
    saveJson(MUTED_STORAGE_KEY, Array.from(mutedSet))
    void kActivityAction(nowMuted ? 'mute' : 'unmute', sessionKey, { muted: nowMuted }).catch(() => {})
    emit()
    return nowMuted
  },

  isUnread(sessionKey: string): boolean {
    return unreadSet.has(sessionKey)
  },

  toggleUnread(sessionKey: string): boolean {
    if (unreadSet.has(sessionKey)) {
      unreadSet.delete(sessionKey)
    } else {
      unreadSet.add(sessionKey)
    }
    const nowUnread = unreadSet.has(sessionKey)
    saveJson(UNREAD_STORAGE_KEY, Array.from(unreadSet))
    void kActivityAction('mark_unread', sessionKey, { unread: nowUnread }).catch(() => {})
    emit()
    return nowUnread
  },

  markRead(sessionKey: string): void {
    if (!unreadSet.has(sessionKey)) return
    unreadSet.delete(sessionKey)
    saveJson(UNREAD_STORAGE_KEY, Array.from(unreadSet))
    void kActivityAction('mark_unread', sessionKey, { unread: false }).catch(() => {})
    emit()
  },

  ackRecord(sessionKey: string, id?: string): void {
    const existing = recordsBySession.get(sessionKey) || []
    const next = id
      ? existing.filter((r) => r.id !== id)
      : existing.filter((r) => r.state === 'working')
    if (next.length === 0) recordsBySession.delete(sessionKey)
    else recordsBySession.set(sessionKey, next)
    unreadSet.delete(sessionKey)
    saveJson(UNREAD_STORAGE_KEY, Array.from(unreadSet))
    void kActivityAction('ack', sessionKey, id).catch(() => {})
    emit()
  },

  updateMatrix(patch: Partial<ActivityNotifyMatrix>): void {
    matrix = {
      ...matrix,
      ...patch,
      working: { ...matrix.working, ...(patch.working || {}) },
      blocked: { ...matrix.blocked, ...(patch.blocked || {}) },
      error: { ...matrix.error, ...(patch.error || {}) },
      done: { ...matrix.done, ...(patch.done || {}) },
    }
    saveJson(MATRIX_STORAGE_KEY, matrix)
    applyToastAnchorAttr()
    emit()
  },

  updateStateChannel(state: NotifiableState, patch: Partial<StateNotifyChannels>): void {
    this.updateMatrix({ [state]: { ...matrix[state], ...patch } })
  },

  /** Return busy/blocked/error/unread sessions among the given keys for BusyCloseDialog. */
  getBusyCloseItems(
    targets: Array<{ node_ip: string; name: string; label?: string }>,
    rosterSessions: Session[] = [],
  ): BusyCloseItem[] {
    if (!matrix.askBeforeClosingBusy) return []
    const sessMap = new Map<string, Session>()
    for (const s of rosterSessions) sessMap.set(`${s.node_ip}/${s.name}`, s)

    const out: BusyCloseItem[] = []
    for (const t of targets) {
      const key = `${t.node_ip}/${t.name}`
      const rec = this.topRecordForSession(key)
      const sess = sessMap.get(key)
      const unread = unreadSet.has(key)

      if (rec && (rec.state === 'blocked' || rec.state === 'error' || rec.state === 'working')) {
        out.push({
          sessionKey: key,
          nodeIp: t.node_ip,
          name: t.name,
          label: t.label || t.name,
          state: rec.state,
          app: rec.app || sess?.command || sess?.provider,
          summary: rec.title || rec.msg || sess?.summary,
        })
      } else if (sess && (sess.state === 'busy' || sess.state === 'waiting')) {
        out.push({
          sessionKey: key,
          nodeIp: t.node_ip,
          name: t.name,
          label: t.label || t.name,
          state: sess.state === 'waiting' ? 'blocked' : 'working',
          app: sess.command || sess.provider,
          summary: sess.state_detail || sess.summary,
        })
      } else if (unread) {
        out.push({
          sessionKey: key,
          nodeIp: t.node_ip,
          name: t.name,
          label: t.label || t.name,
          state: 'unread',
          app: sess?.command || sess?.provider,
          summary: '标记为未读',
        })
      }
    }
    return out
  },
  /**
   * Deliver a unified notification for a roster state edge (`waiting` / `done` / `error`)
   * using the single 4x4 Activity Notification Matrix (replacing legacy `notify.ts`/`useNotifier.ts`).
   * Deduplicates against any active OSC 7501 record of the same state so zero double alerts fire.
   */
  notifyRosterEdge(opts: {
    sessionKey: string
    kind: 'waiting' | 'done' | 'error'
    title: string
    body: string
    stretchKey: string
  }): void {
    const { sessionKey, kind, title, body, stretchKey } = opts
    if (mutedSet.has(sessionKey)) return
    const mapped: NotifiableState =
      kind === 'waiting' ? 'blocked' : kind === 'error' ? 'error' : 'done'
    const cfg = matrix[mapped]
    if (!cfg) return
    // If an OSC 7501 activity record already alerted this session in the same state, skip duplicate alert.
    const topRec = this.topRecordForSession(sessionKey)
    if (topRec && topRec.state === mapped) return
    const stamp = `roster:${mapped}:${stretchKey}`
    if (seenNotifyStamp.get(sessionKey) === stamp) return
    seenNotifyStamp.set(sessionKey, stamp)

    if (cfg.sound && cfg.sound !== 'none') {
      triggerActivitySound(cfg.sound)
    }
    if (
      cfg.webNotify &&
      typeof window !== 'undefined' &&
      'Notification' in window &&
      window.isSecureContext &&
      Notification.permission === 'granted'
    ) {
      try {
        const n = new Notification(title, { body, tag: `kore-act:${sessionKey}` })
        n.onclick = () => {
          try {
            window.focus()
          } catch {
            /* ignore */
          }
          if (jumpHandler) {
            jumpHandler(sessionKey)
          } else {
            window.dispatchEvent(
              new CustomEvent('kore:jump-to-session', { detail: { sessionKey } }),
            )
          }
          n.close()
        }
      } catch {
        /* ignore notification failure */
      }
    }
  },
}

export function useActivityStore(): ActivitySnapshot {
  return useSyncExternalStore(
    activityStore.subscribe,
    activityStore.getSnapshot,
    activityStore.getSnapshot,
  )
}

/**
 * Unified roster edge-detection observer (mounted once in AppShell).
 * Watches roster polls for `waiting` / `done` / `error` transitions and routes alerts
 * strictly through `activityStore.notifyRosterEdge` (the single 4x4 notification matrix).
 * Also ingests real-time OSC 7501 `program_status` records from Rust `kore-daemon`.
 * First roster snapshot only seeds `known` so page reloads never blast stale alerts.
 */
export function useActivityRosterObserver(getVisibleKeys: () => Set<string>): void {
  const { roster, fetchedAt } = useRosterCtx()
  const known = useRef<Map<string, string>>(new Map())
  const seeded = useRef(false)
  const getVisibleRef = useRef(getVisibleKeys)
  useEffect(() => {
    getVisibleRef.current = getVisibleKeys
  }, [getVisibleKeys])

  useEffect(() => {
    if (!roster || roster.ok === false) return
    const sessions = roster.sessions || []
    const oscRecords = extractProgramStatusRecords(sessions)
    if (oscRecords.length > 0) {
      activityStore.ingestBulk(oscRecords, seeded.current)
    }
    const labels: Labels = roster.labels || emptyLabels
    const prefix = roster.prefix || 'kore-'
    const nodes: Record<string, NodeView> = buildNodes(roster.nodes || [])
    const visible = getVisibleRef.current()

    for (const s of sessions) {
      const eff = effectiveState(s, visible, fetchedAt)
      if (eff !== 'waiting' && eff !== 'done' && eff !== 'error') continue
      const key = sessKey(s)
      const stretch = `${eff}:${s.state_since ?? 0}`
      if (known.current.get(key) === stretch) continue
      known.current.set(key, stretch)
      if (!seeded.current) continue
      if (visible.has(key)) continue

      const name = sessName(s, labels, prefix)
      const node = nodeName(s.node_ip, nodes, labels)
      const title =
        eff === 'waiting'
          ? `${name} ${STATE_LABEL.waiting}`
          : eff === 'error'
            ? `${name} ${STATE_LABEL.error}`
            : `${name} ${STATE_LABEL.done}`
      const body =
        eff === 'waiting'
          ? `${node} · 等待你回复`
          : eff === 'error'
            ? `${node} · 运行异常`
            : `${node} · 刚完成一轮`
      activityStore.notifyRosterEdge({
        sessionKey: key,
        kind: eff,
        title,
        body,
        stretchKey: stretch,
      })
    }
    seeded.current = true
  }, [roster, fetchedAt])
}

// Auto-clear `Mark as Unread` whenever the user actively types into a terminal session.
if (typeof window !== 'undefined') {
  window.addEventListener('kore:term-user-input', (e: Event) => {
    const detail = (
      e as CustomEvent<{ nodeIp?: string; name?: string; sessionKey?: string }>
    ).detail
    if (!detail) return
    const key =
      detail.sessionKey ||
      (detail.nodeIp && detail.name ? `${detail.nodeIp}/${detail.name}` : '')
    if (key && unreadSet.has(key)) {
      activityStore.markRead(key)
    }
  })
}
