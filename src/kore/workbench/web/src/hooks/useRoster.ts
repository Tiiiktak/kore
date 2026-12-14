import { useCallback, useEffect } from 'react'
import { clientRuntime, useClientRuntime } from '@/lib/runtime/client-runtime'
import type { Roster } from '@/lib/types'

export interface RosterState {
  roster: Roster | null
  loading: boolean
  error: string | null
  refreshing: boolean
  fetchedAt: number | null
  transport: 'ws' | 'polling'
  connected: boolean
  refresh: () => void
}

// Subscribes to the unified ClientRuntime control stream (`/ws` push-first projection stream
// with automatic REST fallback when disconnected), replacing independent per-component polling.
export function useRoster(pollMs = 6_000): RosterState {
  const snap = useClientRuntime()

  useEffect(() => {
    return clientRuntime.retain(pollMs)
  }, [pollMs])

  const refresh = useCallback(() => {
    void clientRuntime.refresh(true)
  }, [])

  return {
    roster: snap.roster,
    loading: snap.loading,
    error: snap.error,
    refreshing: snap.refreshing,
    fetchedAt: snap.fetchedAt,
    transport: snap.transport,
    connected: snap.connected,
    refresh,
  }
}
