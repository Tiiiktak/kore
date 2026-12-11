import type { PaneSplitNode, SplitDir, SplitPlace } from './types'

export const PANE_GAP = 8
export const PANE_COL_GAP = 4
export const PANE_MIN_W = 260
export const PANE_MIN_H = 180

export interface GroupRect {
  groupId: string
  x: number
  y: number
  w: number
  h: number
}

export interface GroupSash {
  id: string
  dir: SplitDir
  x: number
  y: number
  w: number
  h: number
}

export function computeGroupRects(
  root: PaneSplitNode,
  x: number,
  y: number,
  w: number,
  h: number,
  gap: number = PANE_GAP,
  colGap: number = PANE_COL_GAP,
): { rects: GroupRect[]; sashes: GroupSash[] } {
  const rects: GroupRect[] = []
  const sashes: GroupSash[] = []

  const walk = (node: PaneSplitNode, nx: number, ny: number, nw: number, nh: number) => {
    if (node.type === 'group') {
      rects.push({
        groupId: node.groupId,
        x: nx,
        y: ny,
        w: Math.max(0, nw),
        h: Math.max(0, nh),
      })
      return
    }
    const horiz = node.dir === 'row'
    const g = horiz ? gap : colGap
    const total = horiz ? nw : nh
    const avail = Math.max(0, total - g)
    const ratio = node.ratio > 0.05 && node.ratio < 0.95 ? node.ratio : 0.5
    const a = Math.round(avail * ratio)
    const b = Math.max(0, avail - a)
    if (horiz) {
      walk(node.a, nx, ny, a, nh)
      walk(node.b, nx + a + g, ny, b, nh)
      sashes.push({ id: node.id, dir: 'row', x: nx + a, y: ny, w: g, h: Math.max(0, nh) })
    } else {
      walk(node.a, nx, ny, nw, a)
      walk(node.b, nx, ny + a + g, nw, b)
      sashes.push({ id: node.id, dir: 'col', x: nx, y: ny + a, w: Math.max(0, nw), h: g })
    }
  }

  walk(root, x, y, w, h)
  return { rects, sashes }
}

export function listGroupIds(node: PaneSplitNode, acc: string[] = []): string[] {
  if (node.type === 'group') {
    acc.push(node.groupId)
  } else {
    listGroupIds(node.a, acc)
    listGroupIds(node.b, acc)
  }
  return acc
}

export function collectGroupIds(node: PaneSplitNode, set: Set<string> = new Set()): Set<string> {
  if (node.type === 'group') {
    set.add(node.groupId)
  } else {
    collectGroupIds(node.a, set)
    collectGroupIds(node.b, set)
  }
  return set
}

export function hasGroup(node: PaneSplitNode, groupId: string): boolean {
  if (node.type === 'group') return node.groupId === groupId
  return hasGroup(node.a, groupId) || hasGroup(node.b, groupId)
}

export function findSplitNode(
  node: PaneSplitNode,
  splitId: string,
): Extract<PaneSplitNode, { type: 'split' }> | null {
  if (node.type !== 'split') return null
  if (node.id === splitId) return node
  return findSplitNode(node.a, splitId) || findSplitNode(node.b, splitId)
}

export function regionOfSplit(
  root: PaneSplitNode,
  box: { w: number; h: number },
  splitId: string,
  gap: number = PANE_GAP,
  colGap: number = PANE_COL_GAP,
): { x: number; y: number; w: number; h: number } | null {
  let found: { x: number; y: number; w: number; h: number } | null = null
  const walk = (n: PaneSplitNode, x: number, y: number, w: number, h: number) => {
    if (n.type !== 'split') return
    if (n.id === splitId) found = { x, y, w, h }
    const horiz = n.dir === 'row'
    const g = horiz ? gap : colGap
    const total = horiz ? w : h
    const avail = Math.max(0, total - g)
    const ratio = n.ratio > 0.05 && n.ratio < 0.95 ? n.ratio : 0.5
    const a = Math.round(avail * ratio)
    const b = Math.max(0, avail - a)
    if (horiz) {
      walk(n.a, x, y, a, h)
      walk(n.b, x + a + g, y, b, h)
    } else {
      walk(n.a, x, y, w, a)
      walk(n.b, x, y + a + g, w, b)
    }
  }
  walk(root, 0, 0, box.w, box.h)
  return found
}

export function insertGroupSplit(
  root: PaneSplitNode,
  targetGroupId: string,
  dir: SplitDir,
  place: SplitPlace,
  newGroupId: string,
  splitId: string,
): PaneSplitNode | null {
  if (root.type === 'group') {
    if (root.groupId !== targetGroupId) return null
    const existing: PaneSplitNode = { type: 'group', groupId: root.groupId }
    const added: PaneSplitNode = { type: 'group', groupId: newGroupId }
    return {
      type: 'split',
      id: splitId,
      dir,
      ratio: 0.5,
      a: place === 'before' ? added : existing,
      b: place === 'before' ? existing : added,
    }
  }
  const nextA = insertGroupSplit(root.a, targetGroupId, dir, place, newGroupId, splitId)
  if (nextA) return { ...root, a: nextA }
  const nextB = insertGroupSplit(root.b, targetGroupId, dir, place, newGroupId, splitId)
  if (nextB) return { ...root, b: nextB }
  return null
}

export function removeGroupFromTree(root: PaneSplitNode, groupId: string): PaneSplitNode | null {
  if (root.type === 'group') {
    return root.groupId === groupId ? null : root
  }
  if (root.a.type === 'group' && root.a.groupId === groupId) return root.b
  if (root.b.type === 'group' && root.b.groupId === groupId) return root.a
  const nextA = removeGroupFromTree(root.a, groupId)
  if (nextA !== root.a) return nextA ? { ...root, a: nextA } : root.b
  const nextB = removeGroupFromTree(root.b, groupId)
  if (nextB !== root.b) return nextB ? { ...root, b: nextB } : root.a
  return root
}

export function updateSplitRatio(root: PaneSplitNode, splitId: string, ratio: number): PaneSplitNode {
  if (root.type !== 'split') return root
  if (root.id === splitId) {
    return root.ratio === ratio ? root : { ...root, ratio }
  }
  const nextA = updateSplitRatio(root.a, splitId, ratio)
  if (nextA !== root.a) return { ...root, a: nextA }
  const nextB = updateSplitRatio(root.b, splitId, ratio)
  if (nextB !== root.b) return { ...root, b: nextB }
  return root
}
