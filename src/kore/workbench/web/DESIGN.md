# Kore Soft Onyx — Design System Contract

All UI components in `src/kore/workbench/web` MUST converge on these primitives and tokens rather than inventing ad-hoc styles.

## 1. Surfaces & Elevation
- **Shell Chrome (`#111114` dark / `#f3f4f6` light)**: Outer canvas, left sidebar, and single-row pane headers (`40px` top / `30px` lower vertical split). Zero harsh outer borders.
- **Inset Workspace Cards (`#070708` dark / `#ffffff` light)**: `rounded-[12px]` (`agy-inset-card`) for Chat, Terminal, Files, and Browser panes.
- **Dialogs (`ui/dialog.tsx`)**: `rounded-[20px]`, `p-5`, `bg-popover`, hairline `border-border/75 dark:border-white/[0.09]`, frosted backdrop (`bg-black/45 backdrop-blur-[3px]`). No gray bottom footer stripe — `DialogFooter` is a clean right-aligned action row.
- **Floating Menus / Popovers (`ui/dropdown-menu.tsx`, `ui/popover.tsx`, `ui/context-menu.tsx`)**: `rounded-[14px]`, translucent matte `bg-popover/96 backdrop-blur-md`, hairline border, `rounded-[9px]` interactive rows.
- **Tooltips (`ui/tooltip.tsx`, `Hint.tsx`)**: `rounded-[7px]` dark/light matched matte pill, no arrow, `450ms` hover delay, concise 2–5 word labels + optional `<kbd>` shortcut chip.

## 2. Controls & Geometry
- **Buttons (`ui/button.tsx`)**: Soft rounded pills (`rounded-full`) for actions & icon buttons, `active:scale-[0.98]`, calm hover fills (`bg-foreground/[0.06]`).
- **Inputs (`ui/input.tsx`)**: `rounded-[11px]`, `h-9`, matte `bg-foreground/[0.035]`, hairline border, subtle focus ring.
- **Segmented Controls (`Segmented.tsx`)**: Rounded-full matte track (`bg-foreground/[0.055] p-[2px] ring-1 ring-foreground/[0.06]`) with elevated active pill — identical to the header `[对话 | 终端]` switch.
- **Choice Chips**: Rounded-full toggle pills (`rounded-full px-3 py-1.5 text-xs`), active = solid inverted `bg-foreground text-background`, inactive = matte `bg-foreground/[0.045]`.

## 3. Signal-Only Status Indicators
- **No resting gray dots in the sidebar or pane headers.**
- Idle items display quiet monochrome icons (`MessageSquare` / `Terminal` / `Layers`).
- Glowing/pulsing `StatusDot` renders **only** for active signals: `busy` (green pulse), `waiting` (amber blink), `done` (blue pulse), `dead` (red).
