// REX-44: Floating Which-Key chord hint capsule + active Key Mode indicator.

import { Keyboard, X } from 'lucide-react'
import {
  formatChordForDisplay,
  keybindingsStore,
  useKeybindings,
} from '@/lib/keybindings'

export function WhichKeyHud() {
  const kb = useKeybindings()
  const hasSeq = kb.pendingSequence.length > 0
  const mode = kb.activeMode

  if (!hasSeq && !mode) return null

  return (
    <div
      role="status"
      aria-live="polite"
      className="fixed right-2 bottom-16 z-50 flex max-w-[min(360px,calc(100vw-16px))] flex-col gap-2 rounded-[14px] border border-border/80 bg-popover/96 p-3 text-popover-foreground shadow-lg backdrop-blur-md sm:right-4 dark:border-white/[0.1] dark:shadow-[0_14px_38px_-12px_rgba(0,0,0,0.5)]"
    >
      {mode && (
        <div className="flex items-center justify-between gap-2">
          <div className="flex items-center gap-2">
            <span className="inline-flex items-center gap-1 rounded-full bg-[var(--claude)]/15 px-2 py-0.5 font-mono text-[11px] font-semibold text-[var(--claude)]">
              <Keyboard className="size-3" />
              <span>{mode.label}</span>
            </span>
            <span className="text-[11px] text-muted-foreground">
              {mode.id === 'resize' ? 'H/J/K/L 调比例 · = 均分' : 'Esc / Enter 退出'}
            </span>
          </div>
          <button
            type="button"
            onClick={() => keybindingsStore.popMode(mode.id)}
            aria-label="退出按键模式"
            className="text-muted-foreground hover:bg-foreground/[0.08] hover:text-foreground flex size-5 items-center justify-center rounded-full"
          >
            <X className="size-3" />
          </button>
        </div>
      )}

      {hasSeq && (
        <div className="flex flex-col gap-2">
          <div className="flex items-center justify-between gap-2">
            <div className="flex items-center gap-1.5 text-xs font-medium">
              <span className="rounded-md border border-border/80 bg-foreground/[0.08] px-1.5 py-0.5 font-mono text-[11px]">
                {kb.pendingSequence.map(formatChordForDisplay).join(' › ')} ›
              </span>
              <span className="text-muted-foreground text-[11px]">等待后续按键…</span>
            </div>
            <button
              type="button"
              onClick={() => keybindingsStore.cancelPendingSequence()}
              className="text-muted-foreground hover:text-foreground text-[10.5px]"
            >
              Esc 取消
            </button>
          </div>
          {kb.whichKeyHints.length > 0 && (
            <div className="grid grid-cols-1 gap-1 border-t border-border/60 pt-2">
              {kb.whichKeyHints.slice(0, 10).map((h) => (
                <div
                  key={`${h.key}-${h.commandId}`}
                  className="flex items-center justify-between gap-3 text-[11.5px]"
                >
                  <span className="text-foreground/85 truncate">
                    {h.label.replace(/^和弦[：:]\s*/, '')}
                  </span>
                  <kbd className="shrink-0 rounded border border-border/75 bg-foreground/[0.06] px-1.5 py-0.5 font-mono text-[10px] font-medium">
                    {h.displayKey}
                  </kbd>
                </div>
              ))}
            </div>
          )}
        </div>
      )}
    </div>
  )
}
