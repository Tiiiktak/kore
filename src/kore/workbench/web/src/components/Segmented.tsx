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
      className={cn(
        'inline-flex items-center gap-0.5 rounded-full bg-foreground/[0.055] p-[2px] ring-1 ring-foreground/[0.06]',
        className,
      )}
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
              'inline-flex items-center justify-center gap-1 rounded-full font-medium transition-all duration-150 select-none',
              size === 'xs'
                ? 'h-[22px] px-2.5 text-[11px] leading-none'
                : 'h-[26px] px-3 text-[12px] leading-none',
              active
                ? 'bg-background text-foreground shadow-[0_1px_2px_rgba(0,0,0,0.14)] dark:bg-white/[0.12] dark:text-zinc-50 dark:shadow-[0_1px_3px_rgba(0,0,0,0.35)]'
                : 'text-muted-foreground/75 hover:text-foreground',
              opt.disabled && 'cursor-not-allowed opacity-40 hover:text-muted-foreground/75',
            )}
          >
            {opt.label}
          </button>
        )
      })}
    </div>
  )
}
