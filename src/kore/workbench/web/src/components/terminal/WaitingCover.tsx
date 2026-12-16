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
      className="pointer-events-none absolute inset-0 z-[5] flex items-start justify-center bg-black/22 pt-8 transition-opacity"
    >
      <div className="pointer-events-auto flex max-w-[340px] flex-col items-center gap-2 rounded-[16px] border border-white/[0.11] bg-[#141418]/92 px-4 py-3 text-center text-zinc-100 shadow-xl backdrop-blur-md">
        <div className="flex items-center gap-2 text-[12.5px] font-medium">
          <Icon
            className={
              spinning
                ? 'size-4 shrink-0 animate-spin text-amber-400'
                : state.mode === 'offline'
                  ? 'size-4 shrink-0 text-amber-400'
                  : 'size-4 shrink-0 text-rose-400'
            }
          />
          <span>{state.reason}</span>
        </div>
        {state.detail && (
          <div className="text-[11px] leading-snug text-zinc-400">{state.detail}</div>
        )}
        {queuedChars > 0 && (
          <div className="flex items-center gap-2 rounded-full border border-amber-400/25 bg-amber-500/10 px-2.5 py-0.5 font-mono text-[10.5px] text-amber-200">
            <span>已缓存 {queuedChars} 字符</span>
            {onClearQueue && (
              <button
                type="button"
                onClick={onClearQueue}
                className="underline decoration-amber-300/60 hover:text-white"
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
            className="mt-0.5 inline-flex h-7 items-center gap-1.5 rounded-full bg-white/[0.12] px-3 text-[11.5px] font-medium text-white transition-colors hover:bg-white/[0.2] active:scale-[0.98]"
          >
            <RefreshCw className="size-3" />
            <span>Retry</span>
          </button>
        )}
      </div>
    </div>
  )
}
