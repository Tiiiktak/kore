// Backward-compatible wrapper delegating to the convergent `MobileTerminalDock`.
// Preserves `MobileInput`, `MobileInputProps`, and `UploadFilesResult` exports for
// `TerminalView.tsx`, `QuickTerminalOverlay`, and `FloatingPanesLayer` while routing
// live `TerminalMobileHandle` + contextual `waiting`/`blocked` status into the dock.
// IMPORTANT: Never import `@/lib/pane/store` here — `rex-term-bridge.ts -> TerminalView.tsx ->
// MobileInput.tsx -> pane/store.ts -> rex-term-bridge.ts` creates a top-level circular init crash!
import { useActivityStore } from '@/lib/activity'
import { useClientRuntime } from '@/lib/runtime/client-runtime'
import type { TerminalMobileHandle } from '@/lib/term/mobile-display'
import {
  MobileTerminalDock,
  type UploadFilesResult,
} from '@/components/mobile/MobileTerminalDock'

export type { UploadFilesResult }

export interface MobileInputProps {
  send: (data: string) => void
  setCtrl: (on: boolean) => void
  ctrlArmed: boolean
  keyboardUp: boolean
  compose: boolean
  onComposeChange: (open: boolean) => void
  onUploadFiles?: (files: File[]) => Promise<string[] | UploadFilesResult>
  audioSubId?: number
  getAudioSubId?: () => number
  mobileHandle?: TerminalMobileHandle | null
  sessionStatus?: string
  winId?: string
  nodeIp?: string
  name?: string
}

export function MobileInput({
  send,
  setCtrl,
  ctrlArmed,
  keyboardUp,
  compose,
  onComposeChange,
  onUploadFiles,
  audioSubId = 0,
  getAudioSubId,
  mobileHandle,
  sessionStatus,
  winId,
  nodeIp,
  name,
}: MobileInputProps) {
  const activity = useActivityStore()
  const runtime = useClientRuntime()

  // Derive contextual 'waiting' status from BOTH live roster session state (Claude/Codex/AGY
  // waiting for tool approval) AND OSC 7501 ActivityStore (`blocked`) when not passed explicitly.
  let resolvedStatus = sessionStatus
  if (!resolvedStatus && nodeIp && name) {
    const liveSession = runtime.roster?.sessions?.find(
      (s) => s.node_ip === nodeIp && s.name === name,
    )
    if (liveSession?.state === 'waiting') {
      resolvedStatus = 'waiting'
    } else {
      const recs = activity.bySession[`${nodeIp}/${name}`]
      if (recs?.some((r) => r.state === 'blocked')) {
        resolvedStatus = 'waiting'
      }
    }
  }

  return (
    <MobileTerminalDock
      mobileHandle={mobileHandle}
      send={send}
      setCtrl={setCtrl}
      ctrlArmed={ctrlArmed}
      keyboardUp={keyboardUp}
      compose={compose}
      onComposeChange={onComposeChange}
      onUploadFiles={onUploadFiles}
      audioSubId={audioSubId}
      getAudioSubId={getAudioSubId}
      sessionStatus={resolvedStatus}
      winId={winId}
    />
  )
}
