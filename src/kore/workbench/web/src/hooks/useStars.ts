import { useSyncExternalStore } from 'react'

// Starred (pinned) sessions, local-only, keyed by node_ip/name.
// Shared store so pinning from Sidebar or Overview stays instantly in sync.
const KEY = 'kore.stars'

function load(): Set<string> {
  try {
    return new Set(JSON.parse(localStorage.getItem(KEY) || '[]'))
  } catch {
    return new Set()
  }
}

let stars: Set<string> = load()
const listeners = new Set<() => void>()

function emit() {
  for (const fn of listeners) fn()
}

export function toggleStar(id: string) {
  const next = new Set(stars)
  if (next.has(id)) next.delete(id)
  else next.add(id)
  stars = next
  try {
    localStorage.setItem(KEY, JSON.stringify([...next]))
  } catch {
    /* ignore */
  }
  emit()
}

export function useStars() {
  const cur = useSyncExternalStore(
    (l) => {
      listeners.add(l)
      return () => listeners.delete(l)
    },
    () => stars,
  )
  return { stars: cur, toggle: toggleStar }
}
