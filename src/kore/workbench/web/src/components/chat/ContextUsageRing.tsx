import { useCallback, useEffect, useRef, useState } from 'react'
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover'
import type { ChatUsageSummary } from '@/lib/chat/store'
import { cn } from '@/lib/utils'

const RING_SIZE = 18
const RING_STROKE = 2.2
const RING_RADIUS = (RING_SIZE - RING_STROKE) / 2
const RING_CIRCUMFERENCE = 2 * Math.PI * RING_RADIUS
const HOVER_OPEN_DELAY_MS = 150
const HOVER_CLOSE_DELAY_MS = 100

function fmtTokens(n: number): string {
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(1)}M`
  if (n >= 1_000) return `${(n / 1_000).toFixed(1)}k`
  return String(n)
}

function useContextCardOpen(): {
  open: boolean
  setOpen: (next: boolean) => void
  setOpenAfterHover: (next: boolean) => void
} {
  const [open, setOpenState] = useState(false)
  const cancelPendingHover = useRef<(() => void) | null>(null)

  const dropPendingHover = useCallback(() => {
    cancelPendingHover.current?.()
    cancelPendingHover.current = null
  }, [])

  useEffect(() => dropPendingHover, [dropPendingHover])

  const setOpen = useCallback(
    (next: boolean) => {
      dropPendingHover()
      setOpenState(next)
    },
    [dropPendingHover],
  )

  const setOpenAfterHover = useCallback(
    (next: boolean) => {
      dropPendingHover()
      const onKeyDown = (event: KeyboardEvent) => {
        if (event.key === 'Escape') dropPendingHover()
      }
      const timer = setTimeout(
        () => setOpen(next),
        next ? HOVER_OPEN_DELAY_MS : HOVER_CLOSE_DELAY_MS,
      )
      document.addEventListener('keydown', onKeyDown, true)
      cancelPendingHover.current = () => {
        clearTimeout(timer)
        document.removeEventListener('keydown', onKeyDown, true)
      }
    },
    [dropPendingHover, setOpen],
  )

  return { open, setOpen, setOpenAfterHover }
}

export interface ContextUsageRingProps {
  contextPct: number | null
  usage: ChatUsageSummary
  side?: 'top' | 'bottom'
  align?: 'start' | 'end'
  className?: string
}

export function ContextUsageRing({
  contextPct,
  usage,
  side = 'bottom',
  align = 'end',
  className,
}: ContextUsageRingProps) {
  const cumulativeContextTokens = usage.inputTokens + usage.cacheReadTokens + usage.cacheWriteTokens
  const allTokens = cumulativeContextTokens + usage.outputTokens
  const latestCtx = usage.latestContextTokens
  const ctxWin = usage.contextWindow
  const { open, setOpen, setOpenAfterHover } = useContextCardOpen()

  // Prefer single-turn live context % (from server/transcript) over cumulative sum.
  // Never divide cumulative multi-turn tokens by a hardcoded 200k window!
  const effectivePct =
    contextPct != null
      ? Math.max(0, Math.min(100, Math.round(contextPct)))
      : usage.latestContextPct != null
        ? Math.max(0, Math.min(100, Math.round(usage.latestContextPct)))
        : latestCtx > 0 && ctxWin > 0
          ? Math.max(0, Math.min(100, Math.round((latestCtx / ctxWin) * 100)))
          : null

  if (effectivePct == null && allTokens <= 0) return null

  const pct = effectivePct
  const filled = pct != null ? pct : Math.min(100, Math.max(8, Math.round((latestCtx / (ctxWin || 200_000)) * 100)))
  const critical = pct != null && pct >= 85
  const warn = pct != null && pct >= 70 && pct < 85

  const label =
    pct != null
      ? `上下文占用 ${pct}%${latestCtx > 0 && ctxWin > 0 ? ` (${fmtTokens(latestCtx)} / ${fmtTokens(ctxWin)})` : ''}`
      : `已使用 ${fmtTokens(allTokens)} tokens`
  const microLabel = pct != null ? `${pct}%` : fmtTokens(allTokens)

  const rows: Array<{ label: string; value: string; muted?: boolean }> = []
  if (usage.inputTokens > 0) {
    rows.push({ label: '累计输入', value: usage.inputTokens.toLocaleString() })
  }
  if (usage.outputTokens > 0) {
    rows.push({ label: '累计输出', value: usage.outputTokens.toLocaleString() })
  }
  if (usage.cacheReadTokens > 0) {
    rows.push({ label: '累计缓存读取', value: usage.cacheReadTokens.toLocaleString(), muted: true })
  }
  if (usage.cacheWriteTokens > 0) {
    rows.push({ label: '累计缓存写入', value: usage.cacheWriteTokens.toLocaleString(), muted: true })
  }

  return (
    <div
      className={cn('flex items-center', className)}
      onPointerEnter={(event) => {
        if (event.pointerType === 'mouse') setOpenAfterHover(true)
      }}
      onPointerLeave={(event) => {
        if (event.pointerType === 'mouse') setOpenAfterHover(false)
      }}
      onContextMenu={() => setOpen(false)}
    >
      <Popover open={open} onOpenChange={setOpen}>
        <PopoverTrigger asChild>
          <button
            type="button"
            data-native-chat-context-usage=""
            aria-label={label}
            aria-expanded={open}
            className={cn(
              'inline-flex h-7 items-center justify-center gap-1.5 rounded-full px-2 text-chat-foreground-faint outline-none transition-colors hover:bg-foreground/[0.07] hover:text-chat-foreground focus-visible:ring-2 focus-visible:ring-ring',
              warn && 'text-[var(--warn)] hover:text-[var(--warn)]',
              critical && 'text-destructive hover:text-destructive',
            )}
            onMouseDown={(event) => event.preventDefault()}
            onClick={(event) => {
              event.preventDefault()
              setOpen(true)
            }}
          >
            <svg
              width={RING_SIZE}
              height={RING_SIZE}
              viewBox={`0 0 ${RING_SIZE} ${RING_SIZE}`}
              aria-hidden="true"
              className="shrink-0 -rotate-90"
            >
              <circle
                cx={RING_SIZE / 2}
                cy={RING_SIZE / 2}
                r={RING_RADIUS}
                fill="none"
                stroke="currentColor"
                strokeWidth={RING_STROKE}
                className="opacity-25"
              />
              <circle
                cx={RING_SIZE / 2}
                cy={RING_SIZE / 2}
                r={RING_RADIUS}
                fill="none"
                stroke="currentColor"
                strokeWidth={RING_STROKE}
                strokeLinecap="round"
                strokeDasharray={RING_CIRCUMFERENCE}
                strokeDashoffset={RING_CIRCUMFERENCE * (1 - filled / 100)}
              />
            </svg>
            <span
              aria-hidden="true"
              className={cn(
                'font-mono text-[11.5px] leading-none tabular-nums',
                !warn && !critical && 'text-chat-foreground-faint',
              )}
            >
              {microLabel}
            </span>
          </button>
        </PopoverTrigger>

        <PopoverContent
          aria-label={label}
          side={side}
          align={align}
          sideOffset={8}
          className="w-64 p-3.5"
          onOpenAutoFocus={(event) => event.preventDefault()}
          onCloseAutoFocus={(event) => event.preventDefault()}
        >
          <div className="flex items-baseline justify-between gap-3 text-[13px]">
            <span className="font-medium text-foreground">
              {pct != null ? '上下文窗口' : 'Token 用量'}
            </span>
            <span
              className={cn(
                'font-mono text-xs tabular-nums',
                critical ? 'font-medium text-destructive' : 'text-muted-foreground',
              )}
            >
              {pct != null ? `${pct}%` : fmtTokens(allTokens)}
            </span>
          </div>

          {pct != null && (
            <div
              role="progressbar"
              aria-valuenow={pct}
              aria-valuemin={0}
              aria-valuemax={100}
              aria-label={label}
              className="mt-2 h-1.5 w-full overflow-hidden rounded-full bg-muted"
            >
              <div
                className={cn(
                  'h-full rounded-full transition-all',
                  critical ? 'bg-destructive' : warn ? 'bg-[var(--warn)]' : 'bg-foreground/75',
                )}
                style={{ width: `${pct}%` }}
              />
            </div>
          )}

          {latestCtx > 0 && (
            <div className="mt-2 flex items-baseline justify-between gap-2 text-[11.5px]">
              <span className="text-muted-foreground">当前轮上下文</span>
              <span className="font-mono tabular-nums text-foreground/90">
                {fmtTokens(latestCtx)}
                {ctxWin > 0 ? ` / ${fmtTokens(ctxWin)}` : ''}
              </span>
            </div>
          )}

          {rows.length > 0 && (
            <ul className="mt-3 space-y-1.5 border-t border-border/60 pt-2.5 text-xs">
              {rows.map((row) => (
                <li key={row.label} className="flex items-baseline justify-between gap-3">
                  <span className={cn('min-w-0 truncate', row.muted ? 'text-muted-foreground' : 'text-foreground/90')}>
                    {row.label}
                  </span>
                  <span className="shrink-0 font-mono tabular-nums text-muted-foreground">
                    {row.value}
                  </span>
                </li>
              ))}
              {allTokens > 0 && (
                <li className="flex items-baseline justify-between gap-3 border-t border-border/60 pt-1.5">
                  <span className="min-w-0 truncate font-medium text-foreground">已加载轮次总计</span>
                  <span className="shrink-0 font-mono font-medium tabular-nums text-foreground">
                    {allTokens.toLocaleString()}
                  </span>
                </li>
              )}
            </ul>
          )}

          {(usage.model || usage.hasCost) && (
            <div className="mt-3 space-y-1 border-t border-border pt-2.5 text-xs">
              {usage.model && (
                <div className="flex items-baseline justify-between gap-3">
                  <span className="shrink-0 text-muted-foreground">模型</span>
                  <span
                    className="min-w-0 truncate font-mono text-[11px] text-foreground/90"
                    title={usage.model}
                  >
                    {usage.model}
                  </span>
                </div>
              )}
              {usage.hasCost && (
                <div className="flex items-baseline justify-between gap-3">
                  <span className="shrink-0 text-muted-foreground">费用</span>
                  <span className="shrink-0 font-mono tabular-nums text-foreground/90">
                    ${usage.costUsd.toFixed(4)}
                  </span>
                </div>
              )}
            </div>
          )}
        </PopoverContent>
      </Popover>
    </div>
  )
}
