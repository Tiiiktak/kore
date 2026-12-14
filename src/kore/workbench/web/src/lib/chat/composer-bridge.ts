// Cross-pane Composer 2.0 bridge:
//  - Lets TerminalView send selected terminal output directly to the active ChatComposer
//  - Lets AssistantSelectionToolbar send quoted excerpts from assistant responses into ChatComposer
//  - Manages per-session Draft Stash and sent Prompt History (persisted in localStorage)

import { useSyncExternalStore } from 'react'

export interface ComposerContextChip {
  id: string
  kind: 'quote' | 'terminal'
  label: string
  text: string
  source?: string
  createdAt: number
}

export interface DraftStashItem {
  id: string
  text: string
  chips: ComposerContextChip[]
  savedAt: number
}

const STASH_STORAGE_KEY = 'kore.composer.stash.v1'
const HISTORY_STORAGE_KEY = 'kore.composer.history.v1'
const MAX_HISTORY_PER_SESSION = 30
const MAX_STASH_PER_SESSION = 10

interface BridgeSessionData {
  chips: ComposerContextChip[]
  focusSeq: number
}

const sessionData = new Map<string, BridgeSessionData>()
const listeners = new Set<() => void>()
let activeChatKey = ''
let snapshotVersion = 0

function emit() {
  snapshotVersion += 1
  for (const fn of listeners) fn()
}

function loadJsonMap<T>(storageKey: string): Record<string, T> {
  try {
    const raw = localStorage.getItem(storageKey)
    if (!raw) return {}
    const parsed = JSON.parse(raw)
    return parsed && typeof parsed === 'object' ? (parsed as Record<string, T>) : {}
  } catch {
    return {}
  }
}

function saveJsonMap<T>(storageKey: string, map: Record<string, T>): void {
  try {
    const keys = Object.keys(map)
    if (keys.length > 60) {
      for (const k of keys.slice(0, keys.length - 60)) delete map[k]
    }
    localStorage.setItem(storageKey, JSON.stringify(map))
  } catch {
    /* ignore storage quota errors */
  }
}

export function setActiveComposerKey(key: string): void {
  if (key) activeChatKey = key
}

export function getActiveComposerKey(): string {
  return activeChatKey
}

export function pushComposerContext(
  targetKey: string | null,
  chip: Omit<ComposerContextChip, 'id' | 'createdAt'>,
): string | null {
  const key = targetKey || activeChatKey
  if (!key) return null
  const prev = sessionData.get(key) || { chips: [], focusSeq: 0 }
  const nextChip: ComposerContextChip = {
    ...chip,
    id: `ctx_${Date.now().toString(36)}_${Math.random().toString(36).slice(2, 6)}`,
    createdAt: Date.now(),
  }
  sessionData.set(key, {
    chips: [...prev.chips.slice(-7), nextChip],
    focusSeq: prev.focusSeq + 1,
  })
  emit()
  return key
}

export function removeComposerContext(key: string, chipId: string): void {
  const prev = sessionData.get(key)
  if (!prev) return
  sessionData.set(key, {
    ...prev,
    chips: prev.chips.filter((c) => c.id !== chipId),
  })
  emit()
}

export function clearComposerContexts(key: string): void {
  const prev = sessionData.get(key)
  if (!prev || prev.chips.length === 0) return
  sessionData.set(key, { ...prev, chips: [] })
  emit()
}

export function useComposerBridge(key: string): {
  chips: ComposerContextChip[]
  focusSeq: number
  stash: DraftStashItem[]
  history: string[]
} {
  useSyncExternalStore(
    (cb) => {
      listeners.add(cb)
      return () => listeners.delete(cb)
    },
    () => snapshotVersion,
  )
  const entry = sessionData.get(key)
  const stashMap = loadJsonMap<DraftStashItem[]>(STASH_STORAGE_KEY)
  const histMap = loadJsonMap<string[]>(HISTORY_STORAGE_KEY)
  return {
    chips: entry?.chips ?? EMPTY_CHIPS,
    focusSeq: entry?.focusSeq ?? 0,
    stash: Array.isArray(stashMap[key]) ? stashMap[key] : EMPTY_STASH,
    history: Array.isArray(histMap[key]) ? histMap[key] : EMPTY_HISTORY,
  }
}

const EMPTY_CHIPS: ComposerContextChip[] = []
const EMPTY_STASH: DraftStashItem[] = []
const EMPTY_HISTORY: string[] = []

export function pushDraftStash(key: string, text: string, chips: ComposerContextChip[]): void {
  const clean = text.trim()
  if (!clean && chips.length === 0) return
  const map = loadJsonMap<DraftStashItem[]>(STASH_STORAGE_KEY)
  const list = Array.isArray(map[key]) ? map[key] : []
  const item: DraftStashItem = {
    id: `st_${Date.now().toString(36)}_${Math.random().toString(36).slice(2, 5)}`,
    text,
    chips: [...chips],
    savedAt: Date.now(),
  }
  map[key] = [item, ...list].slice(0, MAX_STASH_PER_SESSION)
  saveJsonMap(STASH_STORAGE_KEY, map)
  emit()
}

export function removeDraftStash(key: string, stashId: string): void {
  const map = loadJsonMap<DraftStashItem[]>(STASH_STORAGE_KEY)
  const list = Array.isArray(map[key]) ? map[key] : []
  map[key] = list.filter((s) => s.id !== stashId)
  saveJsonMap(STASH_STORAGE_KEY, map)
  emit()
}

export function restoreDraftStash(
  key: string,
  stashId: string,
): { text: string; chips: ComposerContextChip[] } | null {
  const map = loadJsonMap<DraftStashItem[]>(STASH_STORAGE_KEY)
  const list = Array.isArray(map[key]) ? map[key] : []
  const found = list.find((s) => s.id === stashId)
  if (!found) return null
  map[key] = list.filter((s) => s.id !== stashId)
  saveJsonMap(STASH_STORAGE_KEY, map)
  const prev = sessionData.get(key) || { chips: [], focusSeq: 0 }
  sessionData.set(key, {
    chips: found.chips.length > 0 ? [...found.chips] : prev.chips,
    focusSeq: prev.focusSeq + 1,
  })
  emit()
  return { text: found.text, chips: found.chips }
}

export function recordPromptHistory(key: string, text: string): void {
  const clean = text.trim()
  if (!clean) return
  const map = loadJsonMap<string[]>(HISTORY_STORAGE_KEY)
  const prev = Array.isArray(map[key]) ? map[key] : []
  const deduped = [clean, ...prev.filter((p) => p !== clean)].slice(0, MAX_HISTORY_PER_SESSION)
  map[key] = deduped
  saveJsonMap(HISTORY_STORAGE_KEY, map)
  emit()
}
