// Shared inline keystroke recorder used by CommandPalette and ShortcutsDialog.
import { useEffect, useState } from 'react'
import { toast } from 'sonner'
import {
  eventToChords,
  formatChordForDisplay,
  keybindingsStore,
} from '@/lib/keybindings'

export function useKeystrokeRecorder(opts?: { requireModifierOnEnterSpace?: boolean }) {
  const [recordingId, setRecordingId] = useState<string | null>(null)
  const requireModifierOnEnterSpace = opts?.requireModifierOnEnterSpace !== false

  useEffect(() => {
    if (!recordingId) return
    const onKey = (e: KeyboardEvent) => {
      if (e.repeat) return
      e.preventDefault()
      e.stopPropagation()
      if (e.key === 'Escape' && !e.metaKey && !e.ctrlKey && !e.altKey) {
        setRecordingId(null)
        return
      }
      if (e.key === 'Backspace' && !e.metaKey && !e.ctrlKey && !e.altKey) {
        keybindingsStore.unbindCommand(recordingId)
        toast('已取消快捷键绑定')
        setRecordingId(null)
        return
      }
      if (
        requireModifierOnEnterSpace &&
        !e.metaKey &&
        !e.ctrlKey &&
        !e.altKey &&
        (e.key === 'Enter' || e.key === ' ')
      ) {
        toast.error('请搭配修饰键（Ctrl / Alt / Cmd）设置全局快捷键')
        return
      }
      const chords = eventToChords(e)
      if (!chords) return
      keybindingsStore.setUserBinding(recordingId, chords.logical)
      toast.success('快捷键已更新', { description: formatChordForDisplay(chords.logical) })
      setRecordingId(null)
    }
    window.addEventListener('keydown', onKey, true)
    return () => window.removeEventListener('keydown', onKey, true)
  }, [recordingId, requireModifierOnEnterSpace])

  return {
    recordingId,
    startRecording: (commandId: string) => setRecordingId(commandId),
    stopRecording: () => setRecordingId(null),
    toggleRecording: (commandId: string) =>
      setRecordingId((prev) => (prev === commandId ? null : commandId)),
  }
}
