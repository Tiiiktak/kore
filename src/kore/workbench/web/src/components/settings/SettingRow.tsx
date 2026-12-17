import type { ReactNode } from 'react'
import { cn } from '@/lib/utils'

export function SettingRow({
  label,
  desc,
  badge,
  children,
  className,
}: {
  label: ReactNode
  desc?: ReactNode
  badge?: ReactNode
  children: ReactNode
  className?: string
}) {
  return (
    <div
      className={cn(
        'flex flex-col items-start gap-2 py-3 first:pt-0 last:pb-0 sm:flex-row sm:items-center sm:justify-between sm:gap-4',
        className,
      )}
    >
      <div className="min-w-0 flex-1">
        <div className="flex flex-wrap items-center gap-1.5 text-[13.5px] font-medium text-foreground">
          <span>{label}</span>
          {badge}
        </div>
        {desc && <p className="mt-0.5 text-xs leading-relaxed text-muted-foreground">{desc}</p>}
      </div>
      <div className="shrink-0 pt-0.5">{children}</div>
    </div>
  )
}

export function SettingSection({
  title,
  desc,
  action,
  children,
  divided = true,
  className,
}: {
  title: string
  desc?: ReactNode
  action?: ReactNode
  children: ReactNode
  divided?: boolean
  className?: string
}) {
  return (
    <section className={cn('flex flex-col gap-2.5', className)}>
      <div className="flex flex-wrap items-start justify-between gap-2">
        <div className="min-w-0 flex-1">
          <h3 className="text-[11.5px] font-semibold tracking-wide text-muted-foreground">
            {title}
          </h3>
          {desc && <p className="mt-0.5 text-xs text-muted-foreground/85">{desc}</p>}
        </div>
        {action && <div className="shrink-0">{action}</div>}
      </div>
      <div
        className={cn(
          'rounded-2xl border border-border/60 bg-foreground/[0.015] px-3.5 py-3 dark:border-white/[0.07] dark:bg-white/[0.02]',
          divided && 'divide-y divide-border/55',
        )}
      >
        {children}
      </div>
    </section>
  )
}
