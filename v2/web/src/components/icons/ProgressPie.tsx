import { cn } from '@/core/utils'

/**
 * Crisp 12px SVG circular progress pie for OSC 9;4 / OSC 7501 progress states
 * in Antigravity Onyx pane headers and sidebar activity rows.
 */
export function ProgressPie({
  progress,
  state,
  className,
}: {
  progress: number | null
  state?: string | null
  className?: string
}) {
  const indeterminate = state === 'indeterminate' || progress === null
  const clamped = progress !== null ? Math.max(0, Math.min(100, progress)) : 35
  const r = 4.5
  const circ = 2 * Math.PI * r
  const offset = circ * (1 - clamped / 100)

  const strokeColor =
    state === 'error'
      ? 'var(--bad)'
      : state === 'paused' || state === 'warning'
        ? 'var(--warn)'
        : 'var(--info)'

  return (
    <svg
      viewBox="0 0 12 12"
      aria-hidden="true"
      className={cn('size-3 shrink-0', indeterminate && 'animate-spin', className)}
    >
      <circle
        cx="6"
        cy="6"
        r={r}
        fill="none"
        stroke="currentColor"
        strokeOpacity="0.18"
        strokeWidth="1.6"
      />
      <circle
        cx="6"
        cy="6"
        r={r}
        fill="none"
        stroke={strokeColor}
        strokeWidth="1.6"
        strokeLinecap="round"
        strokeDasharray={circ}
        strokeDashoffset={offset}
        transform="rotate(-90 6 6)"
      />
    </svg>
  )
}
