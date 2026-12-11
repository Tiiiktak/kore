import { useSyncExternalStore } from 'react'
import type { SessionView } from '@/lib/chat/events'

export interface SessionPref {
  view?: SessionView
  showThinking?: boolean
  autoExpandTools?: boolean
}

const STORAGE_KEY = 'kore.sessprefs.v1'
const LAST_VIEW_KEY = '__last_view__'
const EMPTY_PREF: SessionPref = Object.freeze({})

type PrefMap = Record<string, SessionPref>

function loadPrefs(): PrefMap {
  try {
    const raw = JSON.parse(localStorage.getItem(STORAGE_KEY) || '{}')
    if (raw && typeof raw === 'object' && !Array.isArray(raw)) {
      const out: PrefMap = {}
      for (const [k, v] of Object.entries(raw)) {
        if (!v || typeof v !== 'object' || Array.isArray(v)) continue
        const rec = v as Record<string, unknown>
        const pref: SessionPref = {}
        if (rec.view === 'terminal' || rec.view === 'chat') pref.view = rec.view
        if (typeof rec.showThinking === 'boolean') pref.showThinking = rec.showThinking
        if (typeof rec.autoExpandTools === 'boolean') pref.autoExpandTools = rec.autoExpandTools
        out[k] = pref
      }
      return out
    }
  } catch {
    /* ignore corrupt storage */
  }
  return {}
}

let state: PrefMap = loadPrefs()
const listeners = new Set<() => void>()

function emit() {
  try {
    localStorage.setItem(STORAGE_KEY, JSON.stringify(state))
  } catch {
    /* ignore storage quota errors */
  }
  for (const listener of listeners) listener()
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener)
  return () => listeners.delete(listener)
}

export function sessionPrefKey(nodeIp: string, name: string): string {
  return `${nodeIp}/${name}`
}

export function getSessionPref(key: string): SessionPref {
  return state[key] ?? EMPTY_PREF
}

export function setSessionPref(key: string, patch: Partial<SessionPref>): void {
  const prev = state[key] ?? {}
  const next: SessionPref = { ...prev, ...patch }
  state = { ...state, [key]: next }
  emit()
}

export function getLastSessionView(): SessionView | undefined {
  return state[LAST_VIEW_KEY]?.view
}

export function setLastSessionView(view: SessionView): void {
  const prev = state[LAST_VIEW_KEY]
  if (prev?.view === view) return
  state = { ...state, [LAST_VIEW_KEY]: { view } }
  emit()
}

export function useSessionPref(key: string): SessionPref {
  return useSyncExternalStore(subscribe, () => state[key] ?? EMPTY_PREF)
}
