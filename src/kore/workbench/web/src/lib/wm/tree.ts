// Split-tree model for the multi-window stage. A workspace's layout is a binary tree:
// leaf -> one window; split -> two children divided horizontally (row) or vertically (col)
// by ratio r. Rects are computed from the tree + the measured stage box; windows are NEVER
// reparented (keyed by id in React), only repositioned — so xterm/iframe/ChatView hosts survive.

export type WinType = 'term' | 'web' | 'files'
export type DropZone = 'left' | 'right' | 'top' | 'bottom' | 'center'
export type SplitPlace = 'before' | 'after'

export interface Win {
  id: string
  type: WinType
  state: Record<string, any>
}

export type Node =
  | { t: 'leaf'; win: string }
  | { t: 'split'; id: string; dir: 'row' | 'col'; r: number; a: Node; b: Node }

export interface Workspace {
  id: string
  name: string
  root: Node
  focused: string | null
  zoom: string | null
  group?: string // custom-group id (lib/tabgroups); undefined = ungrouped
}

// Orca-style floating pane cards breathe over --app-canvas with a 6px gap that doubles as the
// split divider track (matching --pane-card-gap: 6px).
export const WM_GAP = 6
export const WM_MIN_W = 240
export const WM_MIN_H = 140

export interface Rect {
  win: string
  x: number
  y: number
  w: number
  h: number
}
export interface Sash {
  id: string
  dir: 'row' | 'col'
  x: number
  y: number
  w: number
  h: number
}

export function computeRects(
  node: Node,
  x: number,
  y: number,
  w: number,
  h: number,
  rects: Rect[],
  sashes: Sash[],
  gap: number = WM_GAP,
) {
  if (node.t === 'leaf') {
    rects.push({ win: node.win, x, y, w, h })
    return
  }
  const horiz = node.dir === 'row'
  const total = horiz ? w : h
  const a = Math.round((total - gap) * node.r)
  const b = total - gap - a
  if (horiz) {
    computeRects(node.a, x, y, a, h, rects, sashes, gap)
    computeRects(node.b, x + a + gap, y, b, h, rects, sashes, gap)
    sashes.push({ id: node.id, dir: 'row', x: x + a, y, w: gap, h })
  } else {
    computeRects(node.a, x, y, w, a, rects, sashes, gap)
    computeRects(node.b, x, y + a + gap, w, b, rects, sashes, gap)
    sashes.push({ id: node.id, dir: 'col', x, y: y + a, w, h: gap })
  }
}

export function leaves(n: Node, set: Set<string>) {
  if (n.t === 'leaf') set.add(n.win)
  else {
    leaves(n.a, set)
    leaves(n.b, set)
  }
}

export function listWins(n: Node, acc: string[] = []): string[] {
  if (n.t === 'leaf') acc.push(n.win)
  else {
    listWins(n.a, acc)
    listWins(n.b, acc)
  }
  return acc
}

export function findSplit(root: Node, id: string): Extract<Node, { t: 'split' }> | null {
  if (root.t !== 'split') return null
  if (root.id === id) return root
  return findSplit(root.a, id) || findSplit(root.b, id)
}

export function parentOf(root: Node, child: Node, par: Node | null = null): Node | null {
  if (root === child) return par
  if (root.t === 'split') return parentOf(root.a, child, root) || parentOf(root.b, child, root)
  return null
}

// Pixel region occupied by a given split node's subtree (for sash drag math).
export function regionOfSplit(
  root: Node,
  box: { w: number; h: number },
  splitId: string,
  gap: number = WM_GAP,
): { x: number; y: number; w: number; h: number } | null {
  let found: { x: number; y: number; w: number; h: number } | null = null
  const walk = (n: Node, x: number, y: number, w: number, h: number) => {
    if (n.t === 'split') {
      if (n.id === splitId) found = { x, y, w, h }
      const horiz = n.dir === 'row'
      const total = horiz ? w : h
      const a = Math.round((total - gap) * n.r)
      const b = total - gap - a
      if (horiz) {
        walk(n.a, x, y, a, h)
        walk(n.b, x + a + gap, y, b, h)
      } else {
        walk(n.a, x, y, w, a)
        walk(n.b, x, y + a + gap, w, b)
      }
    }
  }
  walk(root, 0, 0, box.w, box.h)
  return found
}

export function leafOf(root: Node, winId: string): Node | null {
  let found: Node | null = null
  const walk = (n: Node) => {
    if (n.t === 'leaf') {
      if (n.win === winId) found = n
    } else {
      walk(n.a)
      walk(n.b)
    }
  }
  walk(root)
  return found
}

// ---- Immutable tree transforms ----

// Split `targetWinId` along `dir` ('row' = left/right, 'col' = top/bottom), placing `newWinId`
// before or after the existing pane. Returns null if `targetWinId` is not in `root`.
export function insertSplitAt(
  root: Node,
  targetWinId: string,
  dir: 'row' | 'col',
  place: SplitPlace,
  newWinId: string,
  splitId: string,
): Node | null {
  if (root.t === 'leaf') {
    if (root.win !== targetWinId) return null
    const existing: Node = { t: 'leaf', win: root.win }
    const added: Node = { t: 'leaf', win: newWinId }
    return {
      t: 'split',
      id: splitId,
      dir,
      r: 0.5,
      a: place === 'before' ? added : existing,
      b: place === 'before' ? existing : added,
    }
  }
  const nextA = insertSplitAt(root.a, targetWinId, dir, place, newWinId, splitId)
  if (nextA) return { ...root, a: nextA }
  const nextB = insertSplitAt(root.b, targetWinId, dir, place, newWinId, splitId)
  if (nextB) return { ...root, b: nextB }
  return null
}

// Remove `winId` cleanly without mutating the original tree; collapses its parent split into
// the surviving sibling. Returns null if `winId` was the sole root leaf.
export function removeLeafImmutable(root: Node, winId: string): Node | null {
  if (root.t === 'leaf') {
    return root.win === winId ? null : root
  }
  if (root.a.t === 'leaf' && root.a.win === winId) return root.b
  if (root.b.t === 'leaf' && root.b.win === winId) return root.a
  const nextA = removeLeafImmutable(root.a, winId)
  if (nextA !== root.a) return nextA ? { ...root, a: nextA } : root.b
  const nextB = removeLeafImmutable(root.b, winId)
  if (nextB !== root.b) return nextB ? { ...root, b: nextB } : root.a
  return root
}

// Swap the positions of two leaves in the split tree without touching any split ratios.
export function swapLeavesImmutable(root: Node, winA: string, winB: string): Node {
  if (root.t === 'leaf') {
    if (root.win === winA) return { t: 'leaf', win: winB }
    if (root.win === winB) return { t: 'leaf', win: winA }
    return root
  }
  const nextA = swapLeavesImmutable(root.a, winA, winB)
  const nextB = swapLeavesImmutable(root.b, winA, winB)
  if (nextA === root.a && nextB === root.b) return root
  return { ...root, a: nextA, b: nextB }
}

// Move `sourceWinId` onto `targetWinId` at `zone`:
// - 'center': swap the two panes in place
// - 'left' | 'right' | 'top' | 'bottom': detach `sourceWinId` and insert it as a split beside `targetWinId`
export function moveWinInTree(
  root: Node,
  sourceWinId: string,
  targetWinId: string,
  zone: DropZone,
  splitId: string,
): Node | null {
  if (sourceWinId === targetWinId) return null
  if (!leafOf(root, sourceWinId) || !leafOf(root, targetWinId)) return null
  if (zone === 'center') {
    return swapLeavesImmutable(root, sourceWinId, targetWinId)
  }
  const withoutSource = removeLeafImmutable(root, sourceWinId)
  if (!withoutSource) return null
  const dir: 'row' | 'col' = zone === 'left' || zone === 'right' ? 'row' : 'col'
  const place: SplitPlace = zone === 'left' || zone === 'top' ? 'before' : 'after'
  return insertSplitAt(withoutSource, targetWinId, dir, place, sourceWinId, splitId)
}
