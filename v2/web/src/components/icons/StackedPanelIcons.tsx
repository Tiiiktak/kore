import { useState } from 'react'
import { Folder, Globe, LayoutGrid } from 'lucide-react'
import type { TabPanelDescriptor } from '@/core/objectModel'
import { cn } from '@/core/utils'
import { ProgramIcon } from '@/components/icons/ProgramIcon'

const MAX_VISIBLE = 4

function SinglePanelChip({
  panel,
  isFront,
  stacked,
  onHover,
  onClick,
  zIndex,
}: {
  panel: TabPanelDescriptor
  isFront: boolean
  stacked: boolean
  onHover?: (blockId: string | null) => void
  onClick?: (e: React.MouseEvent, blockId: string) => void
  zIndex: number
}) {
  const ringClass = stacked
    ? isFront
      ? 'ring-[1.5px] ring-foreground/30 shadow-[0_2px_6px_rgba(0,0,0,0.28)] scale-[1.12] -translate-y-[0.5px] opacity-100'
      : 'ring-[1.5px] ring-[var(--worktree-sidebar)] opacity-85 hover:opacity-100'
    : ''

  const inner =
    panel.kind === 'file' ? (
      <span className="inline-flex size-[17px] items-center justify-center rounded-[5px] bg-[var(--claude)]/18 text-[var(--claude)]">
        <Folder className="size-[11px]" strokeWidth={2.1} />
      </span>
    ) : panel.kind === 'browser' ? (
      <span className="inline-flex size-[17px] items-center justify-center rounded-[5px] bg-[var(--info-bg)] text-[var(--info)]">
        <Globe className="size-[11px]" strokeWidth={2.1} />
      </span>
    ) : panel.kind === 'custom' ? (
      <span className="inline-flex size-[17px] items-center justify-center rounded-[5px] bg-[var(--brand-bg)] text-[var(--brand)]">
        <LayoutGrid className="size-[11px]" strokeWidth={2.1} />
      </span>
    ) : (
      <ProgramIcon program={panel.program} size="xs" />
    )

  return (
    <span
      role={onClick ? 'button' : undefined}
      tabIndex={-1}
      title={panel.label}
      data-panel-chip={panel.blockId}
      data-panel-front={isFront ? 'true' : undefined}
      style={{ zIndex }}
      onMouseEnter={() => onHover?.(panel.blockId)}
      onMouseLeave={() => onHover?.(null)}
      onClick={(e) => {
        if (onClick && stacked) {
          e.stopPropagation()
          onClick(e, panel.blockId)
        }
      }}
      className={cn(
        'relative inline-flex shrink-0 items-center justify-center rounded-[5px] bg-[var(--worktree-sidebar)] transition-all duration-200 ease-out',
        ringClass,
        panel.isFloating && 'outline outline-1 outline-[var(--info)]/55',
      )}
    >
      {inner}
    </span>
  )
}

/**
 * Rex-style Tab panel icon(s):
 * - Single panel: renders crisp flavor/program badge.
 * - Multi-panel (>=2): renders overlapping stacked icons (Terminal / Agent / File / Browser)
 *   with dynamic focus/hover z-order — hovering or focusing any panel smoothly elevates it to front.
 */
export function StackedPanelIcons({
  panels,
  hoveredBlockId,
  onHoverBlock,
  onSelectBlock,
}: {
  panels: TabPanelDescriptor[]
  hoveredBlockId?: string | null
  onHoverBlock?: (blockId: string | null) => void
  onSelectBlock?: (blockId: string) => void
}) {
  const [localHoverId, setLocalHoverId] = useState<string | null>(null)

  if (panels.length === 0) {
    return (
      <span className="flex size-[17px] shrink-0 items-center justify-center">
        <span className="bg-muted-foreground/45 size-1.5 rounded-full" />
      </span>
    )
  }

  if (panels.length === 1) {
    return (
      <span className="flex shrink-0 items-center">
        <SinglePanelChip panel={panels[0]} isFront stacked={false} zIndex={1} />
      </span>
    )
  }

  const activeFrontId =
    localHoverId ||
    (hoveredBlockId && panels.some((p) => p.blockId === hoveredBlockId) ? hoveredBlockId : null) ||
    panels.find((p) => p.focused)?.blockId ||
    panels[0].blockId

  const visible = panels.slice(0, MAX_VISIBLE)
  // Ensure the active front panel is always visible even when there are >MAX_VISIBLE panels
  if (!visible.some((p) => p.blockId === activeFrontId)) {
    const front = panels.find((p) => p.blockId === activeFrontId)
    if (front) visible[MAX_VISIBLE - 1] = front
  }
  const extraCount = panels.length - visible.length

  const handleHover = (bid: string | null) => {
    setLocalHoverId(bid)
    onHoverBlock?.(bid)
  }

  const handleClick = (_e: React.MouseEvent, bid: string) => {
    onSelectBlock?.(bid)
  }

  return (
    <span
      data-stacked-panel-icons=""
      data-panel-count={panels.length}
      className="inline-flex shrink-0 items-center"
    >
      <span className="inline-flex items-center -space-x-1.5">
        {visible.map((panel, idx) => {
          const isFront = panel.blockId === activeFrontId
          const baseZ = visible.length - idx
          const zIndex = isFront ? 30 : baseZ
          return (
            <SinglePanelChip
              key={panel.blockId}
              panel={panel}
              isFront={isFront}
              stacked
              zIndex={zIndex}
              onHover={handleHover}
              onClick={onSelectBlock ? handleClick : undefined}
            />
          )
        })}
      </span>
      {extraCount > 0 && (
        <span className="bg-foreground/[0.08] text-muted-foreground ml-1 rounded-full px-1 py-0.2 font-mono text-[9px] leading-none tabular-nums">
          +{extraCount}
        </span>
      )}
    </span>
  )
}
