import { useState } from 'react'
import { cn } from '@/lib/utils'

export interface MinimapEntry {
  key: string
  turnNum: number
  kind: 'user' | 'assistant'
  label: string
  time: string
  tone?: 'normal' | 'warn' | 'error'
  matched?: boolean
}

export interface TimelineMinimapProps {
  entries: MinimapEntry[]
  activeKey: string | null
  onJump: (key: string) => void
}

/**
 * Right-edge conversation turn minimap & hover directory for quick navigation in long threads.
 */
export function TimelineMinimap({ entries, activeKey, onJump }: TimelineMinimapProps) {
  const [hovered, setHovered] = useState(false)

  if (entries.length < 3) return null

  // Directory shows user turns (or fallback to all if no user turns) so long threads stay scannable
  const userEntries = entries.filter((e) => e.kind === 'user')
  const directory = userEntries.length > 0 ? userEntries : entries

  // Compress ticks if there are dozens of groups so the rail stays sleek
  const maxTicks = 44
  const step = entries.length > maxTicks ? entries.length / maxTicks : 1
  const ticks: MinimapEntry[] = []
  for (let i = 0; i < Math.min(entries.length, maxTicks); i++) {
    ticks.push(entries[Math.min(entries.length - 1, Math.floor(i * step))])
  }

  return (
    <div
      onMouseEnter={() => setHovered(true)}
      onMouseLeave={() => setHovered(false)}
      className="pointer-events-auto absolute top-1/2 right-2 z-20 hidden -translate-y-1/2 items-center md:flex"
    >
      {/* Expanded floating turn directory on hover */}
      {hovered && (
        <div className="scrollbar-sleek mr-2 flex max-h-[60vh] w-60 flex-col gap-0.5 overflow-y-auto rounded-2xl border border-border/80 bg-popover/96 p-1.5 shadow-[0_14px_38px_-12px_rgba(0,0,0,0.45)] backdrop-blur-md dark:border-white/[0.1]">
          <div className="flex items-center justify-between px-2 py-1 text-[10.5px] font-medium text-muted-foreground">
            <span>轮次目录</span>
            <span className="font-mono tabular-nums">{directory.length} 轮</span>
          </div>
          {directory.map((item) => {
            const isActive = item.key === activeKey
            return (
              <button
                key={item.key}
                type="button"
                onClick={() => onJump(item.key)}
                className={cn(
                  'flex w-full items-center gap-2 rounded-[9px] px-2 py-1.5 text-left text-xs transition-colors',
                  isActive
                    ? 'bg-foreground/[0.09] font-medium text-foreground'
                    : 'text-muted-foreground hover:bg-accent/70 hover:text-foreground',
                )}
              >
                <span className="shrink-0 font-mono text-[10px] tabular-nums opacity-70">
                  #{item.turnNum}
                </span>
                <span className="min-w-0 flex-1 truncate">{item.label}</span>
                {item.time && (
                  <span className="shrink-0 font-mono text-[10px] tabular-nums opacity-55">
                    {item.time}
                  </span>
                )}
              </button>
            )
          })}
        </div>
      )}

      {/* Slim vertical minimap rail */}
      <div
        aria-label="对话轮次导航"
        className="flex flex-col items-end gap-[3px] rounded-full py-2 pl-2 pr-1"
      >
        {ticks.map((tick) => {
          const isActive = tick.key === activeKey
          return (
            <button
              key={tick.key}
              type="button"
              onClick={() => onJump(tick.key)}
              aria-label={`跳转到 #${tick.turnNum}: ${tick.label}`}
              className="group/tick flex h-2 items-center justify-end py-0.5"
            >
              <span
                className={cn(
                  'block h-[2.5px] rounded-full transition-all',
                  tick.matched
                    ? 'w-4 bg-[var(--warn)]'
                    : tick.tone === 'error'
                      ? 'w-3 bg-destructive/80'
                      : tick.tone === 'warn'
                        ? 'w-3 bg-[var(--warn)]/85'
                        : isActive
                          ? 'w-4 bg-foreground'
                          : tick.kind === 'user'
                            ? 'w-2.5 bg-foreground/40 group-hover/tick:w-3.5 group-hover/tick:bg-foreground/80'
                            : 'w-1.5 bg-foreground/20 group-hover/tick:w-2.5 group-hover/tick:bg-foreground/60',
                )}
              />
            </button>
          )
        })}
      </div>
    </div>
  )
}
