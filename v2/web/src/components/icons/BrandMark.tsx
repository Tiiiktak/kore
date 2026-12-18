import type { ComponentProps } from 'react'

// The Kore brand mark — ▐▛▜▌ / ▝▜▛▘ quadrant glyphs as crisp vector sub-pixels (#d77757 coral).
// Each [x, y] is a 1x2 cell on an 8x8 grid. `animate` runs the shared `termPixelWave` sweep:
//   'none'  — static;
//   'hover' — one diagonal sweep when hovered;
//   'loop'  — continuous diagonal light-sweep (connecting / loading state).
const CELLS: ReadonlyArray<readonly [number, number]> = [
  [2, 0], [3, 0], [4, 0], [5, 0], [6, 0], [7, 0],
  [2, 2], [3, 2], [6, 2], [7, 2],
  [0, 4], [1, 4], [2, 4], [3, 4], [4, 4], [5, 4],
  [2, 6], [3, 6],
]

export function BrandMark({
  animate = 'none',
  className,
  ...rest
}: ComponentProps<'svg'> & { animate?: 'none' | 'hover' | 'loop' }) {
  const hasExplicitColor = Boolean(className && /\btext-/.test(className))
  const svgClass = [
    !hasExplicitColor && 'text-[var(--brand,#d77757)]',
    animate === 'hover' && 'group/mark',
    className,
  ]
    .filter(Boolean)
    .join(' ')

  const cellAnim =
    animate === 'hover'
      ? 'group-hover/mark:[animation:termPixelWave_1.4s_ease-in-out]'
      : animate === 'loop'
        ? '[animation:termPixelWave_1.5s_ease-in-out_infinite]'
        : undefined

  return (
    <svg
      viewBox="0 0 8 8"
      fill="currentColor"
      shapeRendering="crispEdges"
      aria-hidden="true"
      className={svgClass}
      {...rest}
    >
      {CELLS.map(([x, y], i) => (
        <rect
          key={i}
          x={x}
          y={y}
          width="1"
          height="2"
          className={cellAnim}
          style={animate === 'none' ? undefined : { animationDelay: `${((x + y) * 0.05).toFixed(2)}s` }}
        />
      ))}
    </svg>
  )
}
