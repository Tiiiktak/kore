// Safe localStorage helpers immune to SSR, private-browsing quota errors, and corrupted JSON.

export function readStringStorage(key: string): string | null {
  try {
    if (typeof localStorage === 'undefined') return null
    return localStorage.getItem(key)
  } catch {
    return null
  }
}

export function writeStringStorage(key: string, value: string): void {
  try {
    if (typeof localStorage === 'undefined') return
    localStorage.setItem(key, value)
  } catch {
    /* ignore storage quota / privacy mode errors */
  }
}

export function removeStringStorage(key: string): void {
  try {
    if (typeof localStorage === 'undefined') return
    localStorage.removeItem(key)
  } catch {
    /* ignore */
  }
}

export function readJsonStorage<T>(key: string): T | null
export function readJsonStorage<T>(key: string, fallback: T): T
export function readJsonStorage<T>(key: string, fallback?: T): T | null {
  const raw = readStringStorage(key)
  if (raw === null) return fallback === undefined ? null : fallback
  try {
    return JSON.parse(raw) as T
  } catch {
    return fallback === undefined ? null : fallback
  }
}

export function writeJsonStorage<T>(key: string, value: T): void {
  try {
    writeStringStorage(key, JSON.stringify(value))
  } catch {
    /* ignore serialization errors */
  }
}
