import { useSyncExternalStore } from 'react'
import type { Provider } from '@/lib/types'

// App-level dialog flags. The dialogs render once (App), while several surfaces open them
// — overview buttons, the ⌘K palette, sidebar footer, nav version pill — so their open state
// lives here rather than in one component's useState.
export interface RenameTarget {
  kind: 'node' | 'session'
  key: string
  current: string
  placeholder: string
}
export interface NewSessionPrefill {
  node_ip?: string
  cwd?: string
  provider?: Provider | string
}
export type SettingsTab =
  | 'appearance'
  | 'agents'
  | 'terminal'
  | 'notifications'
  | 'remote'
  | 'system'
export type LaunchTab = 'new' | 'adopt' | 'machine'

interface UiState {
  launchOpen: boolean
  launchTab: LaunchTab
  launchPrefill: NewSessionPrefill | null
  settingsOpen: boolean
  settingsTab: SettingsTab
  leader: boolean
  rename: RenameTarget | null
}

let state: UiState = {
  launchOpen: false,
  launchTab: 'new',
  launchPrefill: null,
  settingsOpen: false,
  settingsTab: 'appearance',
  leader: false,
  rename: null,
}
const listeners = new Set<() => void>()

export function setUi(patch: Partial<UiState>) {
  state = { ...state, ...patch }
  for (const l of listeners) l()
}

export function openLaunch(tab: LaunchTab = 'new', prefill?: NewSessionPrefill | null) {
  setUi({
    launchOpen: true,
    launchTab: tab,
    launchPrefill: tab === 'new' ? (prefill ?? null) : null,
  })
}

export function openNewSessionDialog(prefill?: NewSessionPrefill | null) {
  openLaunch('new', prefill)
}

export function openSettings(tab?: SettingsTab) {
  setUi(tab ? { settingsOpen: true, settingsTab: tab } : { settingsOpen: true })
}

export function useUi(): UiState {
  return useSyncExternalStore(
    (l) => {
      listeners.add(l)
      return () => listeners.delete(l)
    },
    () => state,
  )
}
