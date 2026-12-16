// REX-36: Non-destructive semi-transparent reconnect overlay ("Waiting Cover").
// Keeps `pointer-events-none` across the viewport backdrop so local scrollback remains
// 100% scrollable while reconnecting, offline, or degraded!
import { AlertCircle, Loader2, RefreshCw, WifiOff } from 'lucide-react'
import type { WaitingState } from '@/lib/term/terminal'

export interface WaitingCoverProps {
  state: WaitingState | null
  queuedChars?: number
  onRetry: () => void
  onClearQueue?: () => void
}

export function WaitingCover({
  state,
  queuedChars = 0,
  onRetry,
  onClearQueue,
}: WaitingCoverProps) {
  if (!state || !state.visible) return null

  const Icon =
    state.mode === 'offline'
      ? WifiOff
      : state.mode === 'error'
        ? AlertCircle
        : Loader2
  const spinning = state.mode === 'connecting' || state.mode === 'reconnecting' || state.mode === 'degraded'

  return (
    <div
      role="status"
      aria-live="polite"
      className="bg-background/30 dark:bg-black/25 pointer-events-none absolute inset-0 z-[5] flex items-start justify-center pt-8 transition-opacity"
    >
      <div className="border-border/80 bg-popover/95 text-popover-foreground dark:border-white/[0.11] pointer-events-auto flex max-w-[min(340px,calc(100%-24px))] flex-col items-center gap-2 rounded-[16px] border px-4 py-3 text-center shadow-lg backdrop-blur-md dark:shadow-xl">
        <div className="flex items-center gap-2 text-[12.5px] font-medium">
          <Icon
            className={
              spinning
                ? 'size-4 shrink-0 animate-spin text-amber-500 dark:text-amber-400'
                : state.mode === 'offline'
                  ? 'size-4 shrink-0 text-amber-500 dark:text-amber-400'
                  : 'size-4 shrink-0 text-rose-500 dark:text-rose-400'
            }
          />
          <span>{state.reason}</span>
        </div>
        {state.detail && (
          <div className="text-muted-foreground text-[11px] leading-snug">{state.detail}</div>
        )}
        {queuedChars > 0 && (
          <div className="flex items-center gap-2 rounded-full border border-amber-500/30 bg-amber-500/12 px-2.5 py-0.5 font-mono text-[10.5px] text-amber-800 dark:text-amber-200">
            <span>已缓存 {queuedChars} 字符</span>
            {onClearQueue && (
              <button
                type="button"
                onClick={onClearQueue}
                className="underline decoration-amber-600/60 hover:text-foreground dark:decoration-amber-300/60"
              >
                清空 (Esc)
              </button>
            )}
          </div>
        )}
        {state.canRetry && (
          <button
            type="button"
            onClick={onRetry}
            className="bg-foreground/10 text-foreground hover:bg-foreground/16 focus-visible:ring-ring mt-0.5 inline-flex min-h-[32px] items-center gap-1.5 rounded-full px-3.5 text-[11.5px] font-medium transition-colors focus-visible:ring-2 focus-visible:outline-none active:scale-[0.98]"
          >
            <RefreshCw className="size-3" />
            <span>重试</span>
          </button>
        )}
      </div>
    </div>
  )
}
