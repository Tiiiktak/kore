import type { ReactNode } from 'react'
import { cn } from '@/lib/utils'

export interface SegmentedOption<T extends string | number> {
  value: T
  label: ReactNode
  title?: string
  disabled?: boolean
}

export interface SegmentedProps<T extends string | number> {
  options: Array<SegmentedOption<T>>
  value: T
  onChange: (value: T) => void
  size?: 'xs' | 'sm'
  className?: string
  ariaLabel?: string
}

export function Segmented<T extends string | number>({
  options,
  value,
  onChange,
  size = 'sm',
  className,
  ariaLabel,
}: SegmentedProps<T>) {
  return (
    <div
      role="group"
      aria-label={ariaLabel}
      className={cn('bg-muted inline-flex items-center gap-0.5 rounded-md p-0.5', className)}
    >
      {options.map((opt) => {
        const active = opt.value === value
        return (
          <button
            key={String(opt.value)}
            type="button"
            disabled={opt.disabled}
            title={opt.title}
            aria-label={opt.title}
            aria-pressed={active}
            onClick={() => {
              if (!opt.disabled && !active) onChange(opt.value)
            }}
            className={cn(
              'inline-flex items-center justify-center gap-1 rounded-sm border font-medium transition-colors select-none',
              size === 'xs' ? 'px-1.5 py-0.5 text-[11px] leading-4' : 'px-2 py-1 text-xs leading-4',
              active
                ? 'bg-[var(--segment-active)] border-[var(--segment-active-border)] text-foreground shadow-2xs'
                : 'border-transparent text-muted-foreground hover:text-foreground',
              opt.disabled && 'cursor-not-allowed opacity-45 hover:text-muted-foreground',
            )}
          >
            {opt.label}
          </button>
        )
      })}
    </div>
  )
}
