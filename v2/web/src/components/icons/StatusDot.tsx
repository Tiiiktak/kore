function cx(...parts: Array<string | false | null | undefined>): string {
  return parts.filter(Boolean).join(' ')
}

// One status convention, reused on cards, workspace tabs, KPI tiles and the overview alert. Every
// surface reads the same --st-* tokens (app.css), so a state never changes colour by location:
//   green  = working (busy)      — calm breathing ring
//   blue   = just finished (done)— calm breathing ring; a one-shot "去看看" that clears once seen
//   grey   = idle                — steady
//   yellow = needs you (waiting) — urgent flash (急闪)
//   red    = exited / error (dead)
//   hollow = dormant (sleeping PTY, ready to wake)
const MAP: Record<string, { color: string; pulse?: boolean; blink?: boolean; hollow?: boolean }> = {
  busy: { color: 'var(--st-busy)', pulse: true },
  done: { color: 'var(--st-done)', pulse: true },
  waiting: { color: 'var(--st-waiting)', blink: true },
  idle: { color: 'var(--st-idle)' },
  error: { color: 'var(--st-dead)' },
  dead: { color: 'var(--st-dead)' },
  dormant: { color: 'var(--st-dormant)', hollow: true },
}

// The text-tag counterpart of the dot (card state label): same token, tinted background.
export const STATE_TAG: Record<string, string> = {
  busy: 'text-st-busy bg-st-busy-bg',
  waiting: 'text-st-waiting bg-st-waiting-bg font-semibold',
  done: 'text-st-done bg-st-done-bg font-medium',
  error: 'text-st-dead bg-st-dead-bg font-medium',
  dead: 'text-st-dead bg-st-dead-bg',
  dormant: 'text-st-dormant bg-st-dormant-bg',
}

// Active states that deserve a glowing/blinking visual signal in compact chrome
// (sidebar rows, pane headers). Resting states (`idle`, `dormant`) stay clean without gray dots.
export function isSignalState(state?: string | null): boolean {
  return state === 'busy' || state === 'waiting' || state === 'done' || state === 'dead' || state === 'error'
}

export function StatusDot({ state, className }: { state: string; className?: string }) {
  const m = MAP[state] || MAP.idle
  return (
    <span
      className={cx(
        'relative inline-block size-2 shrink-0 rounded-full transition-[background-color,box-shadow,color] duration-300',
        m.pulse && 'kore-pulse',
        m.blink && 'kore-blink',
        className,
      )}
      style={{
        background: m.hollow ? 'transparent' : m.color,
        boxShadow: m.hollow
          ? `inset 0 0 0 1.5px ${m.color}`
          : m.pulse
            ? `0 0 0 2px color-mix(in srgb, ${m.color} 22%, transparent)`
            : undefined,
        color: m.color,
      }}
      aria-hidden
    />
  )
}
