// WebGL2 LRU Pool (MAX_WEBGL_PANES = 4): prevents Chromium's 16-context limit exhaustion
// across multi-pane workbenches without ever poisoning global GPU rendering / backdrop-blur.

export const MAX_WEBGL_PANES = 4

export interface WebglPoolEntry {
  key: string
  isFocused: () => boolean
  isVisible: () => boolean
  release: () => void
  lastUsedAt: number
}

const webglPool = new Map<string, WebglPoolEntry>()
export const webglModelResetters = new Set<() => void>()
let webglPoolTick = 0
let sharedWebglSyncRaf = 0

export function scheduleAllWebglModelResets(): void {
  if (sharedWebglSyncRaf) return
  sharedWebglSyncRaf = requestAnimationFrame(() => {
    sharedWebglSyncRaf = 0
    for (const resetModel of webglModelResetters) {
      try {
        resetModel()
      } catch {
        /* ignore */
      }
    }
  })
}

export function webglPoolSize(): number {
  return webglPool.size
}

export function webglPoolTouch(key: string): void {
  const entry = webglPool.get(key)
  if (entry) entry.lastUsedAt = ++webglPoolTick
}

export function webglPoolRemove(key: string): void {
  webglPool.delete(key)
}

export function webglPoolAcquire(entry: WebglPoolEntry): boolean {
  const existing = webglPool.get(entry.key)
  if (existing) {
    existing.lastUsedAt = ++webglPoolTick
    return true
  }
  while (webglPool.size >= MAX_WEBGL_PANES) {
    let victim: WebglPoolEntry | null = null
    for (const candidate of webglPool.values()) {
      if (candidate.key === entry.key) continue
      if (!victim) {
        victim = candidate
        continue
      }
      const candScore = (candidate.isVisible() ? 2 : 0) + (candidate.isFocused() ? 4 : 0)
      const vicScore = (victim.isVisible() ? 2 : 0) + (victim.isFocused() ? 4 : 0)
      if (
        candScore < vicScore ||
        (candScore === vicScore && candidate.lastUsedAt < victim.lastUsedAt)
      ) {
        victim = candidate
      }
    }
    if (!victim) return false
    webglPool.delete(victim.key)
    try {
      victim.release()
    } catch {
      /* ignore */
    }
  }
  entry.lastUsedAt = ++webglPoolTick
  webglPool.set(entry.key, entry)
  return true
}
