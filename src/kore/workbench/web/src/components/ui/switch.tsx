import { cn } from '@/lib/utils'

export interface SwitchProps {
  checked: boolean
  onCheckedChange: (checked: boolean) => void
  disabled?: boolean
  size?: 'sm' | 'md'
  ariaLabel?: string
  'aria-label'?: string
  id?: string
  className?: string
}

export function Switch({
  checked,
  onCheckedChange,
  disabled = false,
  size = 'md',
  ariaLabel,
  'aria-label': ariaLabelAttr,
  id,
  className,
}: SwitchProps) {
  const label = ariaLabel ?? ariaLabelAttr
  const isSm = size === 'sm'

  return (
    <button
      id={id}
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={label}
      disabled={disabled}
      onClick={() => {
        if (!disabled) onCheckedChange(!checked)
      }}
      className={cn(
        'relative inline-flex shrink-0 items-center rounded-full border transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-1 focus-visible:ring-offset-background',
        isSm ? 'h-5 w-9' : 'h-5.5 w-10',
        disabled ? 'cursor-not-allowed opacity-40' : 'cursor-pointer',
        checked
          ? 'border-transparent bg-[var(--claude)]'
          : 'border-border bg-muted dark:bg-zinc-700/80',
        className,
      )}
    >
      <span
        aria-hidden="true"
        className={cn(
          'pointer-events-none absolute top-1/2 -translate-y-1/2 rounded-full shadow-xs transition-all',
          isSm ? 'size-3.5' : 'size-4',
          checked
            ? isSm
              ? 'left-[18px] bg-white'
              : 'left-[20px] bg-white'
            : 'left-[2px] bg-white/95 dark:bg-zinc-300',
        )}
      />
    </button>
  )
}
