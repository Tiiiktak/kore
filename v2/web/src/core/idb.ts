import type { ServerProfile, TermCacheEntry } from './types'

const DB_NAME = 'kore_v2_app'
const DB_VERSION = 1
const STORE_PROFILES = 'profiles'
const STORE_TERM_CACHE = 'term_cache'
const STORE_KV = 'kv'
const MAX_TERM_CACHE_ENTRIES = 64

interface KvRecord {
  key: string
  value: unknown
}

// Graceful in-memory fallback when IndexedDB is unavailable or blocked.
const memProfiles = new Map<string, ServerProfile>()
const memTermCache = new Map<string, TermCacheEntry>()
const memKv = new Map<string, unknown>()

let dbPromise: Promise<IDBDatabase | null> | null = null

function openDb(): Promise<IDBDatabase | null> {
  if (dbPromise) return dbPromise
  if (typeof indexedDB === 'undefined') {
    dbPromise = Promise.resolve(null)
    return dbPromise
  }
  dbPromise = new Promise<IDBDatabase | null>((resolve) => {
    try {
      const req = indexedDB.open(DB_NAME, DB_VERSION)
      req.onupgradeneeded = () => {
        const db = req.result
        if (!db.objectStoreNames.contains(STORE_PROFILES)) {
          db.createObjectStore(STORE_PROFILES, { keyPath: 'id' })
        }
        if (!db.objectStoreNames.contains(STORE_TERM_CACHE)) {
          db.createObjectStore(STORE_TERM_CACHE, { keyPath: 'key' })
        }
        if (!db.objectStoreNames.contains(STORE_KV)) {
          db.createObjectStore(STORE_KV, { keyPath: 'key' })
        }
      }
      req.onsuccess = () => {
        const db = req.result
        db.onversionchange = () => {
          db.close()
          dbPromise = null
        }
        resolve(db)
      }
      req.onerror = () => resolve(null)
      req.onblocked = () => resolve(null)
    } catch {
      resolve(null)
    }
  })
  return dbPromise
}

function runTx<T>(
  storeName: string,
  mode: IDBTransactionMode,
  op: (store: IDBObjectStore) => IDBRequest<T>,
): Promise<{ ok: true; value: T } | { ok: false }> {
  return openDb().then((db) => {
    if (!db) return { ok: false as const }
    return new Promise((resolve) => {
      try {
        const tx = db.transaction(storeName, mode)
        const store = tx.objectStore(storeName)
        const req = op(store)
        req.onsuccess = () => resolve({ ok: true as const, value: req.result })
        req.onerror = () => resolve({ ok: false as const })
        tx.onabort = () => resolve({ ok: false as const })
      } catch {
        resolve({ ok: false as const })
      }
    })
  })
}

async function pruneTermCacheIfNeeded(): Promise<void> {
  const res = await runTx<TermCacheEntry[]>(STORE_TERM_CACHE, 'readonly', (s) => s.getAll())
  if (!res.ok || res.value.length <= MAX_TERM_CACHE_ENTRIES) return
  const sorted = [...res.value].sort((a, b) => (a.updatedAt || 0) - (b.updatedAt || 0))
  const toDelete = sorted.slice(0, sorted.length - MAX_TERM_CACHE_ENTRIES)
  const db = await openDb()
  if (!db) return
  await new Promise<void>((resolve) => {
    try {
      const tx = db.transaction(STORE_TERM_CACHE, 'readwrite')
      const store = tx.objectStore(STORE_TERM_CACHE)
      for (const item of toDelete) store.delete(item.key)
      tx.oncomplete = () => resolve()
      tx.onerror = () => resolve()
      tx.onabort = () => resolve()
    } catch {
      resolve()
    }
  })
}

export const idb = {
  async getProfiles(): Promise<ServerProfile[]> {
    const res = await runTx<ServerProfile[]>(STORE_PROFILES, 'readonly', (s) => s.getAll())
    const list = res.ok ? res.value : Array.from(memProfiles.values())
    return [...list].sort((a, b) => (b.lastUsedAt || 0) - (a.lastUsedAt || 0))
  },

  async saveProfile(p: ServerProfile): Promise<void> {
    memProfiles.set(p.id, p)
    await runTx(STORE_PROFILES, 'readwrite', (s) => s.put(p))
  },

  async deleteProfile(id: string): Promise<void> {
    memProfiles.delete(id)
    await runTx(STORE_PROFILES, 'readwrite', (s) => s.delete(id))
  },

  async getTermCache(key: string): Promise<TermCacheEntry | null> {
    const res = await runTx<TermCacheEntry | undefined>(STORE_TERM_CACHE, 'readonly', (s) =>
      s.get(key),
    )
    if (res.ok) return res.value ?? null
    return memTermCache.get(key) ?? null
  },

  async putTermCache(entry: TermCacheEntry): Promise<void> {
    memTermCache.set(entry.key, entry)
    if (memTermCache.size > MAX_TERM_CACHE_ENTRIES) {
      const oldest = Array.from(memTermCache.values()).sort((a, b) => a.updatedAt - b.updatedAt)[0]
      if (oldest) memTermCache.delete(oldest.key)
    }
    const res = await runTx(STORE_TERM_CACHE, 'readwrite', (s) => s.put(entry))
    if (res.ok) {
      pruneTermCacheIfNeeded().catch(() => undefined)
    }
  },

  async deleteTermCache(key: string): Promise<void> {
    memTermCache.delete(key)
    await runTx(STORE_TERM_CACHE, 'readwrite', (s) => s.delete(key))
  },

  async getKV<T>(key: string): Promise<T | null> {
    const res = await runTx<KvRecord | undefined>(STORE_KV, 'readonly', (s) => s.get(key))
    if (res.ok) return res.value ? (res.value.value as T) : null
    return memKv.has(key) ? (memKv.get(key) as T) : null
  },

  async setKV<T>(key: string, value: T): Promise<void> {
    memKv.set(key, value)
    await runTx(STORE_KV, 'readwrite', (s) => s.put({ key, value } satisfies KvRecord))
  },

  async clearAll(): Promise<void> {
    memProfiles.clear()
    memTermCache.clear()
    memKv.clear()
    const db = await openDb()
    if (!db) return
    await new Promise<void>((resolve) => {
      try {
        const tx = db.transaction([STORE_PROFILES, STORE_TERM_CACHE, STORE_KV], 'readwrite')
        tx.objectStore(STORE_PROFILES).clear()
        tx.objectStore(STORE_TERM_CACHE).clear()
        tx.objectStore(STORE_KV).clear()
        tx.oncomplete = () => resolve()
        tx.onerror = () => resolve()
        tx.onabort = () => resolve()
      } catch {
        resolve()
      }
    })
  },
}
