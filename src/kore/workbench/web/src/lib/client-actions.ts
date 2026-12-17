// Unified Browser Client Action Registry & Live WS v3 `client_action` Dispatcher.
// Aligned with `keybindings.ts` command IDs and `layout_ops.py` tree operations so
// `kore -C CLIENT do <action> [KEY=VALUE...]` drives live browser workbenches cleanly.

import { safeHttpUrl } from '@/lib/api'
import { paneStore } from '@/lib/pane/store'
import { hasGroup, listGroupIds } from '@/lib/pane/tree'
import type { PaneState, PaneTab, Workspace } from '@/lib/pane/types'
import { kws } from '@/lib/term/kws'
import type { Roster, Session } from '@/lib/types'

export interface ClientActionMeta {
  session_key?: string
  block_id?: string
}

export interface ClientActionResult {
  ok: boolean
  result?: unknown
  error?: string
}

export interface ClientActionParamHint {
  type: 'string' | 'number' | 'boolean' | 'object'
  required?: boolean
  enum?: string[]
  description: string
}

export type ClientActionHandlerFn = (
  args: Record<string, unknown>,
  meta: ClientActionMeta,
) => Promise<ClientActionResult> | ClientActionResult

export interface ClientActionSpec {
  id: string
  description: string
  params: Record<string, ClientActionParamHint>
  defaultHandler: ClientActionHandlerFn
}

const uiOverrides = new Map<string, ClientActionHandlerFn>()
let rosterProvider: (() => Roster | null) | null = null
let kwsWired = false
let lastAnnouncedWsId = ''
let lastAnnouncedGroupId = ''

function asString(v: unknown): string {
  return typeof v === 'string' ? v.trim() : ''
}

function asNumber(v: unknown): number | undefined {
  if (typeof v === 'number' && Number.isFinite(v)) return v
  if (typeof v === 'string' && v.trim()) {
    const n = Number(v.trim())
    if (Number.isFinite(n)) return n
  }
  return undefined
}

function asBoolean(v: unknown): boolean | undefined {
  if (typeof v === 'boolean') return v
  if (typeof v === 'string') {
    const low = v.trim().toLowerCase()
    if (low === 'true' || low === '1' || low === 'on' || low === 'yes') return true
    if (low === 'false' || low === '0' || low === 'off' || low === 'no') return false
  }
  return undefined
}

function normalizeRatio(raw: unknown): number | undefined {
  const n = asNumber(raw)
  if (n === undefined) return undefined
  return n > 1 && n <= 100 ? n / 100 : n
}

function normalizeMoveDirection(raw: string): 'left' | 'right' | 'above' | 'below' | null {
  switch (raw.toLowerCase()) {
    case 'left':
      return 'left'
    case 'right':
      return 'right'
    case 'above':
    case 'up':
    case 'top':
      return 'above'
    case 'below':
    case 'down':
    case 'bottom':
      return 'below'
    default:
      return null
  }
}

function normalizeCardinalDirection(raw: string): 'left' | 'right' | 'up' | 'down' | null {
  switch (raw.toLowerCase()) {
    case 'left':
      return 'left'
    case 'right':
      return 'right'
    case 'up':
    case 'above':
    case 'top':
      return 'up'
    case 'down':
    case 'below':
    case 'bottom':
      return 'down'
    default:
      return null
  }
}

function getLiveRoster(): Roster | null {
  try {
    return rosterProvider ? rosterProvider() : null
  } catch {
    return null
  }
}

function resolveSessionFromRoster(query: {
  sessionKey?: string
  blockId?: string
  name?: string
  nodeIp?: string
}): Session | null {
  const roster = getLiveRoster()
  if (!roster || !Array.isArray(roster.sessions)) return null
  const prefix = roster.prefix || 'kore-'
  const sessions = roster.sessions

  if (query.sessionKey) {
    const exact = sessions.find((s) => `${s.node_ip}/${s.name}` === query.sessionKey)
    if (exact) return exact
  }

  if (query.blockId) {
    const bid = query.blockId
    const byBlock = sessions.find((s) => {
      const rec = s as unknown as Record<string, unknown>
      return (
        s.entity_id === bid ||
        s.pane_id === bid ||
        rec.block_id === bid ||
        rec.session_id === bid ||
        `${s.node_ip}/${s.name}` === bid
      )
    })
    if (byBlock) return byBlock
  }

  if (query.name) {
    const targetName = query.name
    const prefixed = targetName.startsWith(prefix) ? targetName : `${prefix}${targetName}`
    const match = sessions.find((s) => {
      if (query.nodeIp && s.node_ip !== query.nodeIp) return false
      if (s.name === targetName || s.name === prefixed) return true
      const lbl = roster.labels?.sessions?.[`${s.node_ip}/${s.name}`]?.name
      return Boolean(lbl && lbl.toLowerCase() === targetName.toLowerCase())
    })
    if (match) return match
  }

  return null
}

function tabMatchesSessionKey(tab: PaneTab, sessionKey: string, prefix = 'kore-'): boolean {
  if (tab.kind !== 'chat' && tab.kind !== 'terminal') return false
  if (`${tab.node_ip}/${tab.name}` === sessionKey) return true
  const slash = sessionKey.indexOf('/')
  if (slash > 0) {
    const ip = sessionKey.slice(0, slash)
    const name = sessionKey.slice(slash + 1)
    if (tab.node_ip === ip && (tab.name === name || tab.name === `${prefix}${name}`)) return true
  }
  return false
}

/**
 * Resolve a pane `groupId` in the active workspace (or optionally across all workspaces)
 * from any combination of `groupId`, `blockId`, `sessionKey`, or `name`.
 */
function findGroupInState(
  s: PaneState,
  opts: {
    groupId?: string
    blockId?: string
    sessionKey?: string
    name?: string
    allowCrossWorkspace?: boolean
  },
): { workspaceId: string; groupId: string } | null {
  const roster = getLiveRoster()
  const prefix = roster?.prefix || 'kore-'

  let resolvedSessionKey = opts.sessionKey || ''
  if (!resolvedSessionKey && (opts.blockId || opts.name)) {
    const live = resolveSessionFromRoster({ blockId: opts.blockId, name: opts.name })
    if (live) resolvedSessionKey = `${live.node_ip}/${live.name}`
  }

  const wsOrder = opts.allowCrossWorkspace
    ? [s.activeWorkspaceId, ...s.workspaceOrder.filter((id) => id !== s.activeWorkspaceId)]
    : [s.activeWorkspaceId]

  for (const wid of wsOrder) {
    const ws = s.workspaces[wid]
    if (!ws) continue
    const layout = wid === s.activeWorkspaceId ? s : ws.layout

    // 1. Direct groupId match
    if (opts.groupId && layout.groups[opts.groupId] && hasGroup(layout.root, opts.groupId)) {
      return { workspaceId: wid, groupId: opts.groupId }
    }

    // 2. Direct blockId == groupId or tabId match
    if (opts.blockId) {
      if (layout.groups[opts.blockId] && hasGroup(layout.root, opts.blockId)) {
        return { workspaceId: wid, groupId: opts.blockId }
      }
      for (const gid of listGroupIds(layout.root)) {
        const g = layout.groups[gid]
        if (g && g.tabIds.includes(opts.blockId)) {
          return { workspaceId: wid, groupId: gid }
        }
      }
    }

    // 3. Match by resolved session_key (`node_ip/name`)
    if (resolvedSessionKey) {
      for (const gid of listGroupIds(layout.root)) {
        const g = layout.groups[gid]
        if (!g) continue
        for (const tid of g.tabIds) {
          const tab = layout.tabs[tid]
          if (tab && tabMatchesSessionKey(tab, resolvedSessionKey, prefix)) {
            return { workspaceId: wid, groupId: gid }
          }
        }
      }
    }

    // 4. Match by bare session name or tab label
    if (opts.name) {
      const target = opts.name
      const prefixed = target.startsWith(prefix) ? target : `${prefix}${target}`
      for (const gid of listGroupIds(layout.root)) {
        const g = layout.groups[gid]
        if (!g) continue
        for (const tid of g.tabIds) {
          const tab = layout.tabs[tid]
          if (!tab || (tab.kind !== 'chat' && tab.kind !== 'terminal')) continue
          if (
            tab.name === target ||
            tab.name === prefixed ||
            (tab.label && tab.label.toLowerCase() === target.toLowerCase())
          ) {
            return { workspaceId: wid, groupId: gid }
          }
        }
      }
    }
  }

  return null
}

function resolveActiveGroupTarget(
  args: Record<string, unknown>,
  meta: ClientActionMeta,
  fallbackToFocused = true,
): string | null {
  const s = paneStore.get()
  const groupId = asString(args.group_id) || asString(args.groupId)
  const blockId = asString(args.block_id) || asString(args.blockId) || meta.block_id || ''
  const sessionKey =
    asString(args.session_key) || asString(args.sessionKey) || meta.session_key || ''
  const name = asString(args.name)

  if (groupId || blockId || sessionKey || name) {
    const hit = findGroupInState(s, {
      groupId: groupId || undefined,
      blockId: blockId || undefined,
      sessionKey: sessionKey || undefined,
      name: name || undefined,
      allowCrossWorkspace: false,
    })
    if (hit) return hit.groupId
    if (groupId) return null
  }

  return fallbackToFocused ? paneStore.activeGroupId() : null
}

function resolveWorkspaceTarget(
  s: PaneState,
  args: Record<string, unknown>,
): Workspace | null {
  const wsId = asString(args.workspace_id) || asString(args.workspaceId) || asString(args.window_id)
  if (wsId && s.workspaces[wsId]) return s.workspaces[wsId]

  const index = asNumber(args.index)
  if (index !== undefined && Number.isInteger(index) && index >= 1 && index <= s.workspaceOrder.length) {
    const id = s.workspaceOrder[index - 1]
    if (id && s.workspaces[id]) return s.workspaces[id]
  }

  const label = (asString(args.label) || asString(args.title) || asString(args.name)).toLowerCase()
  if (label) {
    for (const id of s.workspaceOrder) {
      const ws = s.workspaces[id]
      if (!ws) continue
      if (ws.title && ws.title.toLowerCase() === label) return ws
    }
    for (const id of s.workspaceOrder) {
      const ws = s.workspaces[id]
      if (!ws) continue
      if (ws.title && ws.title.toLowerCase().includes(label)) return ws
    }
  }

  return s.workspaces[s.activeWorkspaceId] ?? null
}

function activeLayoutSnapshot(): Record<string, unknown> {
  const s = paneStore.get()
  return {
    active_workspace_id: s.activeWorkspaceId,
    focused_group_id: s.focusedGroupId,
    zoomed_group_id: paneStore.zoomedGroupId(),
    group_ids: listGroupIds(s.root),
  }
}

const ACTION_SPECS: ClientActionSpec[] = [
  // ---- Pane Splitting ----
  {
    id: 'pane.split.right',
    description: 'Split the target (or focused) pane horizontally to the right.',
    params: {
      group_id: { type: 'string', description: 'Optional anchor group ID (defaults to focused pane).' },
      block_id: { type: 'string', description: 'Optional anchor block ID.' },
      ratio: { type: 'number', description: 'Optional split ratio (0.08..0.92 or 8..92%).' },
    },
    defaultHandler: (args, meta) => {
      const gid = resolveActiveGroupTarget(args, meta, true)
      if (!gid) return { ok: false, error: 'Target pane not found' }
      const newGroupId = paneStore.splitGroup(gid, 'row', undefined, {
        place: 'after',
        ratio: normalizeRatio(args.ratio),
      })
      return { ok: true, result: { group_id: newGroupId, ...activeLayoutSnapshot() } }
    },
  },
  {
    id: 'pane.split.down',
    description: 'Split the target (or focused) pane vertically below.',
    params: {
      group_id: { type: 'string', description: 'Optional anchor group ID (defaults to focused pane).' },
      block_id: { type: 'string', description: 'Optional anchor block ID.' },
      ratio: { type: 'number', description: 'Optional split ratio (0.08..0.92 or 8..92%).' },
    },
    defaultHandler: (args, meta) => {
      const gid = resolveActiveGroupTarget(args, meta, true)
      if (!gid) return { ok: false, error: 'Target pane not found' }
      const newGroupId = paneStore.splitGroup(gid, 'col', undefined, {
        place: 'after',
        ratio: normalizeRatio(args.ratio),
      })
      return { ok: true, result: { group_id: newGroupId, ...activeLayoutSnapshot() } }
    },
  },
  {
    id: 'pane.split.left',
    description: 'Split the target (or focused) pane horizontally to the left.',
    params: {
      group_id: { type: 'string', description: 'Optional anchor group ID (defaults to focused pane).' },
      block_id: { type: 'string', description: 'Optional anchor block ID.' },
      ratio: { type: 'number', description: 'Optional split ratio (0.08..0.92 or 8..92%).' },
    },
    defaultHandler: (args, meta) => {
      const gid = resolveActiveGroupTarget(args, meta, true)
      if (!gid) return { ok: false, error: 'Target pane not found' }
      const newGroupId = paneStore.splitGroup(gid, 'row', undefined, {
        place: 'before',
        ratio: normalizeRatio(args.ratio),
      })
      return { ok: true, result: { group_id: newGroupId, ...activeLayoutSnapshot() } }
    },
  },
  {
    id: 'pane.split.up',
    description: 'Split the target (or focused) pane vertically above.',
    params: {
      group_id: { type: 'string', description: 'Optional anchor group ID (defaults to focused pane).' },
      block_id: { type: 'string', description: 'Optional anchor block ID.' },
      ratio: { type: 'number', description: 'Optional split ratio (0.08..0.92 or 8..92%).' },
    },
    defaultHandler: (args, meta) => {
      const gid = resolveActiveGroupTarget(args, meta, true)
      if (!gid) return { ok: false, error: 'Target pane not found' }
      const newGroupId = paneStore.splitGroup(gid, 'col', undefined, {
        place: 'before',
        ratio: normalizeRatio(args.ratio),
      })
      return { ok: true, result: { group_id: newGroupId, ...activeLayoutSnapshot() } }
    },
  },
  {
    id: 'pane.split.auto',
    description: 'Smart best-fit split along the longer dimension of the target pane.',
    params: {
      group_id: { type: 'string', description: 'Optional anchor group ID (defaults to focused pane).' },
      block_id: { type: 'string', description: 'Optional anchor block ID.' },
    },
    defaultHandler: (args, meta) => {
      const gid = resolveActiveGroupTarget(args, meta, true)
      if (!gid) return { ok: false, error: 'Target pane not found' }
      const newGroupId = paneStore.splitAuto(gid)
      return { ok: true, result: { group_id: newGroupId, ...activeLayoutSnapshot() } }
    },
  },

  // ---- Pane Focus / Zoom / Move / Swap / Resize / Balance / Float / Close ----
  {
    id: 'pane.focus',
    description: 'Focus a pane by direction, group_id, block_id, session_key, or 1-based index.',
    params: {
      direction: {
        type: 'string',
        enum: ['left', 'right', 'up', 'down', 'next', 'prev'],
        description: 'Directional or sequential focus movement.',
      },
      group_id: { type: 'string', description: 'Exact group ID to focus.' },
      block_id: { type: 'string', description: 'Block/entity ID to focus.' },
      session_key: { type: 'string', description: 'Session key (node_ip/name) to focus.' },
      index: { type: 'number', description: '1-based pane index in the active workspace.' },
      wrap: { type: 'boolean', description: 'Wrap around when using next/prev (default true).' },
    },
    defaultHandler: (args, meta) => {
      const s = paneStore.get()
      const groupId = asString(args.group_id) || asString(args.groupId)
      const blockId = asString(args.block_id) || asString(args.blockId)
      const sessionKey = asString(args.session_key) || asString(args.sessionKey)
      const direction = asString(args.direction).toLowerCase()
      const index = asNumber(args.index)

      if (groupId || blockId || sessionKey) {
        const hit = findGroupInState(s, {
          groupId: groupId || undefined,
          blockId: blockId || undefined,
          sessionKey: sessionKey || undefined,
          allowCrossWorkspace: true,
        })
        if (!hit) return { ok: false, error: 'Target pane not found' }
        if (hit.workspaceId !== s.activeWorkspaceId) {
          paneStore.activateWorkspace(hit.workspaceId)
        }
        paneStore.focusGroup(hit.groupId)
        return { ok: true, result: activeLayoutSnapshot() }
      }

      if (direction === 'next' || direction === 'prev') {
        const ids = listGroupIds(s.root)
        if (ids.length === 0) return { ok: false, error: 'No panes in active workspace' }
        const curIdx = Math.max(0, ids.indexOf(paneStore.activeGroupId()))
        const delta = direction === 'next' ? 1 : -1
        const wrap = asBoolean(args.wrap) !== false
        let nextIdx = curIdx + delta
        if (wrap) {
          nextIdx = (nextIdx + ids.length) % ids.length
        } else {
          nextIdx = Math.max(0, Math.min(ids.length - 1, nextIdx))
        }
        paneStore.focusGroup(ids[nextIdx])
        return { ok: true, result: activeLayoutSnapshot() }
      }

      if (direction) {
        const cardinal = normalizeCardinalDirection(direction)
        if (!cardinal) return { ok: false, error: `Invalid focus direction: ${direction}` }
        const nextId = paneStore.focusDirection(cardinal)
        return {
          ok: true,
          result: { moved: Boolean(nextId), ...activeLayoutSnapshot() },
        }
      }

      if (index !== undefined && Number.isInteger(index)) {
        const ids = listGroupIds(s.root)
        if (index < 1 || index > ids.length) {
          return { ok: false, error: `Pane index ${index} out of range (1..${ids.length})` }
        }
        paneStore.focusGroup(ids[index - 1])
        return { ok: true, result: activeLayoutSnapshot() }
      }

      if (meta.block_id || meta.session_key) {
        const hit = findGroupInState(s, {
          blockId: meta.block_id,
          sessionKey: meta.session_key,
          allowCrossWorkspace: true,
        })
        if (hit) {
          if (hit.workspaceId !== s.activeWorkspaceId) {
            paneStore.activateWorkspace(hit.workspaceId)
          }
          paneStore.focusGroup(hit.groupId)
          return { ok: true, result: activeLayoutSnapshot() }
        }
      }

      return { ok: false, error: 'pane.focus requires direction, group_id, block_id, or index' }
    },
  },
  {
    id: 'pane.focus.left',
    description: 'Move pane focus left.',
    params: {},
    defaultHandler: () => {
      const nextId = paneStore.focusDirection('left')
      return { ok: true, result: { moved: Boolean(nextId), ...activeLayoutSnapshot() } }
    },
  },
  {
    id: 'pane.focus.right',
    description: 'Move pane focus right.',
    params: {},
    defaultHandler: () => {
      const nextId = paneStore.focusDirection('right')
      return { ok: true, result: { moved: Boolean(nextId), ...activeLayoutSnapshot() } }
    },
  },
  {
    id: 'pane.focus.up',
    description: 'Move pane focus up.',
    params: {},
    defaultHandler: () => {
      const nextId = paneStore.focusDirection('up')
      return { ok: true, result: { moved: Boolean(nextId), ...activeLayoutSnapshot() } }
    },
  },
  {
    id: 'pane.focus.down',
    description: 'Move pane focus down.',
    params: {},
    defaultHandler: () => {
      const nextId = paneStore.focusDirection('down')
      return { ok: true, result: { moved: Boolean(nextId), ...activeLayoutSnapshot() } }
    },
  },
  {
    id: 'pane.zoom',
    description: 'Toggle or explicitly set zoom on the target (or focused) pane.',
    params: {
      group_id: { type: 'string', description: 'Optional group ID to zoom.' },
      block_id: { type: 'string', description: 'Optional block ID to zoom.' },
      mode: {
        type: 'string',
        enum: ['toggle', 'on', 'off'],
        description: 'Zoom mode (default: toggle).',
      },
    },
    defaultHandler: (args, meta) => {
      const rawMode = asString(args.mode).toLowerCase()
      const mode: 'toggle' | 'on' | 'off' =
        rawMode === 'on' || rawMode === 'off' || rawMode === 'toggle' ? rawMode : 'toggle'
      if (mode === 'off') {
        paneStore.setZoom(null, 'off')
        return { ok: true, result: activeLayoutSnapshot() }
      }
      const gid = resolveActiveGroupTarget(args, meta, true)
      if (!gid) return { ok: false, error: 'Target pane not found' }
      paneStore.setZoom(gid, mode)
      return { ok: true, result: activeLayoutSnapshot() }
    },
  },
  {
    id: 'pane.move',
    description: 'Move a pane beside an anchor pane in a given direction without restarting its terminal.',
    params: {
      source_group_id: { type: 'string', description: 'Source group ID (defaults to focused pane).' },
      source_block_id: { type: 'string', description: 'Optional source block ID.' },
      direction: {
        type: 'string',
        required: true,
        enum: ['left', 'right', 'above', 'below'],
        description: 'Placement direction relative to anchor pane.',
      },
      anchor_group_id: { type: 'string', required: true, description: 'Anchor group ID.' },
      anchor_block_id: { type: 'string', description: 'Optional anchor block ID.' },
      ratio: { type: 'number', description: 'Optional split ratio (0.08..0.92 or 8..92%).' },
    },
    defaultHandler: (args, meta) => {
      const s = paneStore.get()
      const dir = normalizeMoveDirection(asString(args.direction))
      if (!dir) {
        return { ok: false, error: 'pane.move requires direction (left|right|above|below)' }
      }
      const srcGroupArg = asString(args.source_group_id) || asString(args.sourceGroupId) || asString(args.group_id)
      const srcBlockArg = asString(args.source_block_id) || asString(args.sourceBlockId) || asString(args.block_id) || meta.block_id || ''
      const srcHit =
        srcGroupArg || srcBlockArg
          ? findGroupInState(s, {
              groupId: srcGroupArg || undefined,
              blockId: srcBlockArg || undefined,
              allowCrossWorkspace: false,
            })
          : { workspaceId: s.activeWorkspaceId, groupId: paneStore.activeGroupId() }
      if (!srcHit) return { ok: false, error: 'Source pane not found in active workspace' }

      const anchorGroupArg = asString(args.anchor_group_id) || asString(args.anchorGroupId)
      const anchorBlockArg = asString(args.anchor_block_id) || asString(args.anchorBlockId)
      const anchorHit =
        anchorGroupArg || anchorBlockArg
          ? findGroupInState(s, {
              groupId: anchorGroupArg || undefined,
              blockId: anchorBlockArg || undefined,
              allowCrossWorkspace: false,
            })
          : null
      if (!anchorHit) return { ok: false, error: 'Anchor pane not found in active workspace' }
      if (srcHit.groupId === anchorHit.groupId) {
        return { ok: false, error: 'Source and anchor panes must be distinct' }
      }

      const moved = paneStore.moveGroupRelative(
        srcHit.groupId,
        dir,
        anchorHit.groupId,
        normalizeRatio(args.ratio),
      )
      if (!moved) return { ok: false, error: 'Failed to move pane' }
      return {
        ok: true,
        result: {
          source_group_id: srcHit.groupId,
          anchor_group_id: anchorHit.groupId,
          direction: dir,
          ...activeLayoutSnapshot(),
        },
      }
    },
  },
  {
    id: 'pane.swap',
    description: 'Swap two panes in the active workspace split tree while preserving live terminals.',
    params: {
      a_group_id: { type: 'string', required: true, description: 'First group ID (defaults to focused pane if omitted).' },
      b_group_id: { type: 'string', required: true, description: 'Second group ID.' },
      a_block_id: { type: 'string', description: 'Optional first block ID.' },
      b_block_id: { type: 'string', description: 'Optional second block ID.' },
    },
    defaultHandler: (args, meta) => {
      const s = paneStore.get()
      const aGroupArg = asString(args.a_group_id) || asString(args.aGroupId)
      const aBlockArg = asString(args.a_block_id) || asString(args.aBlockId) || meta.block_id || ''
      const bGroupArg = asString(args.b_group_id) || asString(args.bGroupId)
      const bBlockArg = asString(args.b_block_id) || asString(args.bBlockId)

      const hitA =
        aGroupArg || aBlockArg
          ? findGroupInState(s, {
              groupId: aGroupArg || undefined,
              blockId: aBlockArg || undefined,
              allowCrossWorkspace: false,
            })
          : { workspaceId: s.activeWorkspaceId, groupId: paneStore.activeGroupId() }
      const hitB =
        bGroupArg || bBlockArg
          ? findGroupInState(s, {
              groupId: bGroupArg || undefined,
              blockId: bBlockArg || undefined,
              allowCrossWorkspace: false,
            })
          : null

      if (!hitA || !hitB) return { ok: false, error: 'Both panes must exist in active workspace' }
      if (hitA.groupId === hitB.groupId) {
        return { ok: false, error: 'Cannot swap a pane with itself' }
      }

      const swapped = paneStore.swapGroups(hitA.groupId, hitB.groupId)
      if (!swapped) return { ok: false, error: 'Failed to swap panes' }
      return {
        ok: true,
        result: {
          a_group_id: hitA.groupId,
          b_group_id: hitB.groupId,
          ...activeLayoutSnapshot(),
        },
      }
    },
  },
  {
    id: 'pane.resize',
    description: 'Resize a split pane by ratio, delta, or directional step.',
    params: {
      group_id: { type: 'string', description: 'Optional group ID (defaults to focused pane).' },
      block_id: { type: 'string', description: 'Optional block ID.' },
      direction: {
        type: 'string',
        enum: ['left', 'right', 'up', 'down'],
        description: 'Optional resize direction.',
      },
      delta: { type: 'number', description: 'Relative delta (-0.5..0.5 or -50..50%).' },
      ratio: { type: 'number', description: 'Absolute ratio (0.08..0.92 or 8..92%).' },
    },
    defaultHandler: (args, meta) => {
      const gid = resolveActiveGroupTarget(args, meta, true)
      if (!gid) return { ok: false, error: 'Target pane not found' }
      const dirRaw = asString(args.direction)
      const direction = dirRaw ? normalizeCardinalDirection(dirRaw) : null
      if (dirRaw && !direction) {
        return { ok: false, error: `Invalid resize direction: ${dirRaw}` }
      }
      const delta = asNumber(args.delta) ?? asNumber(args.step)
      const ratio = asNumber(args.ratio)
      const ok = paneStore.resizeGroup({
        groupId: gid,
        direction: direction || undefined,
        delta,
        ratio,
      })
      if (!ok) return { ok: false, error: 'No matching split ancestor to resize' }
      return { ok: true, result: activeLayoutSnapshot() }
    },
  },
  {
    id: 'pane.resize.left',
    description: 'Nudge focused horizontal split left.',
    params: { step: { type: 'number', description: 'Step size (default 0.05).' } },
    defaultHandler: (args) => {
      const step = asNumber(args.step) ?? asNumber(args.delta) ?? 0.05
      const ok = paneStore.resizeFocusedSplit('left', step)
      return { ok, result: activeLayoutSnapshot(), ...(ok ? {} : { error: 'No horizontal split to resize' }) }
    },
  },
  {
    id: 'pane.resize.right',
    description: 'Nudge focused horizontal split right.',
    params: { step: { type: 'number', description: 'Step size (default 0.05).' } },
    defaultHandler: (args) => {
      const step = asNumber(args.step) ?? asNumber(args.delta) ?? 0.05
      const ok = paneStore.resizeFocusedSplit('right', step)
      return { ok, result: activeLayoutSnapshot(), ...(ok ? {} : { error: 'No horizontal split to resize' }) }
    },
  },
  {
    id: 'pane.resize.up',
    description: 'Nudge focused vertical split up.',
    params: { step: { type: 'number', description: 'Step size (default 0.05).' } },
    defaultHandler: (args) => {
      const step = asNumber(args.step) ?? asNumber(args.delta) ?? 0.05
      const ok = paneStore.resizeFocusedSplit('up', step)
      return { ok, result: activeLayoutSnapshot(), ...(ok ? {} : { error: 'No vertical split to resize' }) }
    },
  },
  {
    id: 'pane.resize.down',
    description: 'Nudge focused vertical split down.',
    params: { step: { type: 'number', description: 'Step size (default 0.05).' } },
    defaultHandler: (args) => {
      const step = asNumber(args.step) ?? asNumber(args.delta) ?? 0.05
      const ok = paneStore.resizeFocusedSplit('down', step)
      return { ok, result: activeLayoutSnapshot(), ...(ok ? {} : { error: 'No vertical split to resize' }) }
    },
  },
  {
    id: 'pane.balance',
    description: 'Rebalance all split ratios equally in the active workspace.',
    params: {
      force: { type: 'boolean', description: 'Override manually dragged sashes (default true).' },
    },
    defaultHandler: (args) => {
      paneStore.balanceSplits({ force: asBoolean(args.force) !== false })
      return { ok: true, result: activeLayoutSnapshot() }
    },
  },
  {
    id: 'pane.float',
    description: 'Detach the target (or focused) pane into a floating window.',
    params: {
      group_id: { type: 'string', description: 'Optional group ID to float.' },
      block_id: { type: 'string', description: 'Optional block ID to float.' },
    },
    defaultHandler: (args, meta) => {
      const gid = resolveActiveGroupTarget(args, meta, true)
      if (!gid) return { ok: false, error: 'Target pane not found' }
      const floatingId = paneStore.floatGroup(gid)
      if (!floatingId) return { ok: false, error: 'Pane has no active tab to float' }
      return { ok: true, result: { floating_id: floatingId, ...activeLayoutSnapshot() } }
    },
  },
  {
    id: 'pane.float.minimize',
    description: 'Toggle minimize on the frontmost (or specified) floating pane.',
    params: {
      floating_id: { type: 'string', description: 'Optional floating pane ID.' },
    },
    defaultHandler: (args) => {
      const fltId = asString(args.floating_id) || asString(args.floatingId) || undefined
      const ok = paneStore.toggleMinimizeFloatingPane(fltId)
      return ok ? { ok: true, result: { toggled: true } } : { ok: false, error: 'No floating pane to toggle' }
    },
  },
  {
    id: 'pane.close',
    description: 'Close the target (or focused) pane.',
    params: {
      group_id: { type: 'string', description: 'Optional group ID to close.' },
      block_id: { type: 'string', description: 'Optional block ID to close.' },
      force: { type: 'boolean', description: 'Skip busy confirmation guard (default true for remote RPC).' },
    },
    defaultHandler: (args, meta) => {
      const gid = resolveActiveGroupTarget(args, meta, true)
      if (!gid) return { ok: false, error: 'Target pane not found' }
      paneStore.closeGroup(gid)
      return { ok: true, result: { closed_group_id: gid, ...activeLayoutSnapshot() } }
    },
  },

  // ---- Window (Workspace) CRUD ----
  {
    id: 'window.new',
    description: 'Create and activate a new workspace window.',
    params: {
      label: { type: 'string', description: 'Optional workspace title/label.' },
      node_ip: { type: 'string', description: 'Optional host node IP.' },
      cwd: { type: 'string', description: 'Optional working directory.' },
    },
    defaultHandler: (args) => {
      const title = asString(args.label) || asString(args.title) || undefined
      const node_ip = asString(args.node_ip) || undefined
      const cwd = asString(args.cwd) || undefined
      const workspaceId = paneStore.createWorkspace({ title, node_ip, cwd })
      return { ok: true, result: { workspace_id: workspaceId, ...activeLayoutSnapshot() } }
    },
  },
  {
    id: 'window.focus',
    description: 'Focus a workspace window by workspace_id, 1-based index, label, or prev/next direction.',
    params: {
      workspace_id: { type: 'string', description: 'Workspace ID.' },
      index: { type: 'number', description: '1-based workspace index.' },
      label: { type: 'string', description: 'Workspace title/label match.' },
      direction: { type: 'string', enum: ['prev', 'next'], description: 'Cycle to previous or next workspace.' },
    },
    defaultHandler: (args) => {
      const s = paneStore.get()
      const dir = asString(args.direction).toLowerCase()
      if ((dir === 'prev' || dir === 'next') && s.workspaceOrder.length > 0) {
        const curIdx = Math.max(0, s.workspaceOrder.indexOf(s.activeWorkspaceId))
        const nextIdx = (curIdx + (dir === 'prev' ? -1 : 1) + s.workspaceOrder.length) % s.workspaceOrder.length
        paneStore.activateWorkspace(s.workspaceOrder[nextIdx])
        return { ok: true, result: activeLayoutSnapshot() }
      }
      const ws = resolveWorkspaceTarget(s, args)
      if (!ws) return { ok: false, error: 'Target workspace not found' }
      paneStore.activateWorkspace(ws.id)
      return { ok: true, result: activeLayoutSnapshot() }
    },
  },
  {
    id: 'window.rename',
    description: 'Rename the active (or specified) workspace window.',
    params: {
      workspace_id: { type: 'string', description: 'Optional workspace ID (defaults to active workspace).' },
      label: { type: 'string', required: true, description: 'New workspace title/label.' },
    },
    defaultHandler: (args) => {
      const s = paneStore.get()
      const wsId = asString(args.workspace_id) || asString(args.workspaceId) || s.activeWorkspaceId
      if (!s.workspaces[wsId]) return { ok: false, error: 'Target workspace not found' }
      const label = asString(args.label) || asString(args.title)
      paneStore.renameWorkspace(wsId, label)
      return { ok: true, result: { workspace_id: wsId, label, ...activeLayoutSnapshot() } }
    },
  },
  {
    id: 'window.close',
    description: 'Close the active (or specified) workspace window.',
    params: {
      workspace_id: { type: 'string', description: 'Optional workspace ID (defaults to active workspace).' },
    },
    defaultHandler: (args) => {
      const s = paneStore.get()
      const ws = resolveWorkspaceTarget(s, args)
      if (!ws) return { ok: false, error: 'Target workspace not found' }
      paneStore.closeWorkspace(ws.id)
      return { ok: true, result: { closed_workspace_id: ws.id, ...activeLayoutSnapshot() } }
    },
  },
  {
    id: 'workspace.prev',
    description: 'Switch to the previous workspace window.',
    params: {},
    defaultHandler: () => {
      const s = paneStore.get()
      if (s.workspaceOrder.length > 1) {
        const curIdx = Math.max(0, s.workspaceOrder.indexOf(s.activeWorkspaceId))
        const nextIdx = (curIdx - 1 + s.workspaceOrder.length) % s.workspaceOrder.length
        paneStore.activateWorkspace(s.workspaceOrder[nextIdx])
      }
      return { ok: true, result: activeLayoutSnapshot() }
    },
  },
  {
    id: 'workspace.next',
    description: 'Switch to the next workspace window.',
    params: {},
    defaultHandler: () => {
      const s = paneStore.get()
      if (s.workspaceOrder.length > 1) {
        const curIdx = Math.max(0, s.workspaceOrder.indexOf(s.activeWorkspaceId))
        const nextIdx = (curIdx + 1) % s.workspaceOrder.length
        paneStore.activateWorkspace(s.workspaceOrder[nextIdx])
      }
      return { ok: true, result: activeLayoutSnapshot() }
    },
  },

  // ---- Session & Browser UI Actions ----
  {
    id: 'session.select',
    description: 'Select and open a session by session_key, block_id, or name.',
    params: {
      session_key: { type: 'string', description: 'Session key (<node_ip>/<name>).' },
      block_id: { type: 'string', description: 'Block or entity ID.' },
      name: { type: 'string', description: 'Session name or label.' },
      node_ip: { type: 'string', description: 'Optional node IP disambiguator.' },
      kind: { type: 'string', enum: ['chat', 'terminal'], description: 'Optional view mode override.' },
    },
    defaultHandler: (args, meta) => {
      const s = paneStore.get()
      const sessionKey = asString(args.session_key) || asString(args.sessionKey) || meta.session_key || ''
      const blockId = asString(args.block_id) || asString(args.blockId) || meta.block_id || ''
      const name = asString(args.name)
      const nodeIp = asString(args.node_ip) || asString(args.nodeIp)

      const hit = findGroupInState(s, {
        blockId: blockId || undefined,
        sessionKey: sessionKey || undefined,
        name: name || undefined,
        allowCrossWorkspace: true,
      })
      if (hit) {
        paneStore.setMainMode('workbench')
        if (hit.workspaceId !== s.activeWorkspaceId) paneStore.activateWorkspace(hit.workspaceId)
        paneStore.focusGroup(hit.groupId)
        return { ok: true, result: activeLayoutSnapshot() }
      }

      if (sessionKey && sessionKey.includes('/')) {
        const slash = sessionKey.indexOf('/')
        paneStore.setMainMode('workbench')
        paneStore.openSession({
          node_ip: sessionKey.slice(0, slash),
          name: sessionKey.slice(slash + 1),
          writable: true,
          kind: args.kind === 'chat' || args.kind === 'terminal' ? args.kind : undefined,
        })
        return { ok: true, result: activeLayoutSnapshot() }
      }

      if (nodeIp && name) {
        paneStore.setMainMode('workbench')
        paneStore.openSession({
          node_ip: nodeIp,
          name,
          writable: true,
          kind: args.kind === 'chat' || args.kind === 'terminal' ? args.kind : undefined,
        })
        return { ok: true, result: activeLayoutSnapshot() }
      }

      return { ok: false, error: 'Session not found (pass session_key, block_id, or name)' }
    },
  },
  {
    id: 'chrome.toggle_sidebar',
    description: 'Toggle or set sidebar open state.',
    params: {
      open: { type: 'boolean', description: 'Optional explicit open state (omit to toggle).' },
    },
    defaultHandler: (args) => {
      const explicit = asBoolean(args.open)
      if (explicit !== undefined) {
        paneStore.setLeftOpen(explicit)
      } else {
        paneStore.toggleLeft()
      }
      return { ok: true, result: { left_open: paneStore.get().leftOpen } }
    },
  },
  {
    id: 'chrome.cycle_dock',
    description: 'Cycle or set the workspace sidebar dock position.',
    params: {
      position: {
        type: 'string',
        enum: ['left', 'right', 'top', 'bottom'],
        description: 'Optional explicit dock position.',
      },
    },
    defaultHandler: (args) => {
      const pos = asString(args.position).toLowerCase()
      if (pos === 'left' || pos === 'right' || pos === 'top' || pos === 'bottom') {
        paneStore.setDockPosition(pos)
      } else {
        paneStore.cycleDockPosition()
      }
      return { ok: true, result: { dock_position: paneStore.get().dockPosition } }
    },
  },
  {
    id: 'activity.toggle',
    description: 'Toggle or open the cross-host Activity Mode drawer.',
    params: {
      open: { type: 'boolean', description: 'Optional explicit open state.' },
      filter: { type: 'string', enum: ['all', 'blocked', 'done'], description: 'Optional activity filter.' },
    },
    defaultHandler: (args) => {
      const filterRaw = asString(args.filter).toLowerCase()
      const filter =
        filterRaw === 'blocked' || filterRaw === 'done' || filterRaw === 'all'
          ? filterRaw
          : undefined
      if (typeof window !== 'undefined') {
        window.dispatchEvent(new CustomEvent('kore:activity-open', { detail: { filter } }))
      }
      return { ok: true, result: { dispatched: 'activity.toggle', filter: filter || null } }
    },
  },
  {
    id: 'palette.open',
    description: 'Open the Command Palette or Go to Anything modal.',
    params: {
      mode: { type: 'string', enum: ['all', 'go'], description: 'Palette mode (default: all).' },
    },
    defaultHandler: (args) => {
      const mode = asString(args.mode).toLowerCase() === 'go' ? 'go' : 'all'
      if (typeof window !== 'undefined') {
        const ev = mode === 'go' ? 'kore:open-go-to-anything' : 'kore:open-command-palette'
        window.dispatchEvent(new CustomEvent(ev, { detail: { mode } }))
      }
      return { ok: true, result: { mode } }
    },
  },
  {
    id: 'quick_terminal.toggle',
    description: 'Toggle the Global Quick Terminal overlay.',
    params: {
      open: { type: 'boolean', description: 'Optional explicit open state.' },
      node_ip: { type: 'string', description: 'Optional preferred host node IP.' },
    },
    defaultHandler: (args) => {
      const nodeIp = asString(args.node_ip) || asString(args.nodeIp) || undefined
      if (typeof window !== 'undefined') {
        window.dispatchEvent(new CustomEvent('kore:quick-terminal-toggle', { detail: { nodeIp } }))
      }
      return { ok: true, result: { dispatched: 'quick_terminal.toggle', node_ip: nodeIp || null } }
    },
  },
  {
    id: 'client.url.open',
    description: 'Open a validated http/https URL in a browser tab or embedded Kore browser pane.',
    params: {
      url: { type: 'string', required: true, description: 'HTTP(S) URL to open.' },
      mode: {
        type: 'string',
        enum: ['tab', 'browser_pane', 'notice'],
        description: 'Open target (default: tab with clickable toast fallback).',
      },
    },
    defaultHandler: (args) => {
      const safeUrl = safeHttpUrl(asString(args.url))
      if (!safeUrl) {
        return { ok: false, error: 'Invalid or unsafe URL (only http:// and https:// are allowed)' }
      }
      const mode = asString(args.mode).toLowerCase() || 'tab'
      if (mode === 'browser_pane') {
        const tabId = paneStore.openBrowser(safeUrl)
        return { ok: true, result: { url: safeUrl, mode, tab_id: tabId, ...activeLayoutSnapshot() } }
      }
      let opened = false
      if (typeof window !== 'undefined') {
        if (mode !== 'notice') {
          try {
            opened = Boolean(window.open(safeUrl, '_blank', 'noopener,noreferrer'))
          } catch {
            opened = false
          }
        }
        window.dispatchEvent(
          new CustomEvent('kore:open-url', {
            detail: { url: safeUrl, ts: Date.now() },
          }),
        )
      }
      return { ok: true, result: { url: safeUrl, mode, popup_opened: opened } }
    },
  },
  {
    id: 'nav.back',
    description: 'Navigate backward in pane/workspace focus history.',
    params: {},
    defaultHandler: () => {
      const navigated = paneStore.navigateBack()
      return { ok: true, result: { navigated, ...activeLayoutSnapshot() } }
    },
  },
  {
    id: 'nav.forward',
    description: 'Navigate forward in pane/workspace focus history.',
    params: {},
    defaultHandler: () => {
      const navigated = paneStore.navigateForward()
      return { ok: true, result: { navigated, ...activeLayoutSnapshot() } }
    },
  },
]

const SPEC_MAP = new Map<string, ClientActionSpec>(ACTION_SPECS.map((spec) => [spec.id, spec]))

export const ClientActionRegistry = {
  specs: SPEC_MAP,

  list(): Array<{
    id: string
    description: string
    params: Record<string, ClientActionParamHint>
  }> {
    return ACTION_SPECS.map(({ id, description, params }) => ({ id, description, params }))
  },

  listNames(): string[] {
    return ACTION_SPECS.map((s) => s.id)
  },

  get(action: string): ClientActionSpec | undefined {
    return SPEC_MAP.get(action)
  },

  has(action: string): boolean {
    return SPEC_MAP.has(action) || uiOverrides.has(action)
  },

  registerOverride(action: string, handler: ClientActionHandlerFn): () => void {
    uiOverrides.set(action, handler)
    return () => {
      if (uiOverrides.get(action) === handler) {
        uiOverrides.delete(action)
      }
    }
  },

  setRosterProvider(provider: () => Roster | null): () => void {
    rosterProvider = provider
    return () => {
      if (rosterProvider === provider) rosterProvider = null
    }
  },
}

export function listClientActionNames(): string[] {
  const names = new Set<string>(ACTION_SPECS.map((s) => s.id))
  for (const key of uiOverrides.keys()) names.add(key)
  return Array.from(names)
}

export function registerClientActionOverride(
  action: string,
  handler: ClientActionHandlerFn,
): () => void {
  return ClientActionRegistry.registerOverride(action, handler)
}

export function registerClientActionRosterProvider(provider: () => Roster | null): () => void {
  return ClientActionRegistry.setRosterProvider(provider)
}

export async function executeClientAction(
  action: string,
  args?: Record<string, unknown>,
  meta?: ClientActionMeta,
): Promise<ClientActionResult> {
  const cleanAction = typeof action === 'string' ? action.trim() : ''
  if (!cleanAction) {
    return { ok: false, error: 'Missing client action name' }
  }
  const safeArgs: Record<string, unknown> =
    args && typeof args === 'object' && !Array.isArray(args) ? args : {}
  const safeMeta: ClientActionMeta = meta && typeof meta === 'object' ? meta : {}

  const handler = uiOverrides.get(cleanAction) ?? SPEC_MAP.get(cleanAction)?.defaultHandler
  if (!handler) {
    return { ok: false, error: `Unknown client action: ${cleanAction}` }
  }
  try {
    const res = await handler(safeArgs, safeMeta)
    return res && typeof res === 'object' ? res : { ok: true, result: res }
  } catch (err) {
    return {
      ok: false,
      error: err instanceof Error ? err.message : String(err || 'Client action execution failed'),
    }
  }
}

export function wireKwsClientActions(): void {
  if (kwsWired) return
  kwsWired = true

  kws.setClientMetaProvider(() => {
    const s = paneStore.get()
    return {
      kind: 'browser',
      client_actions: listClientActionNames(),
      active_workspace_id: s.activeWorkspaceId,
      focused_group_id: s.focusedGroupId,
    }
  })

  kws.setClientActionHandler((frame) => {
    return executeClientAction(
      frame.action,
      frame.args,
      {
        session_key: frame.session_key,
        block_id: frame.block_id,
      },
    )
  })

  // Keep server WS_SESSIONS active_workspace_id / focused_group_id fresh on workspace/focus changes
  const initState = paneStore.get()
  lastAnnouncedWsId = initState.activeWorkspaceId
  lastAnnouncedGroupId = initState.focusedGroupId
  paneStore.subscribe(() => {
    const s = paneStore.get()
    if (
      s.activeWorkspaceId === lastAnnouncedWsId &&
      s.focusedGroupId === lastAnnouncedGroupId
    ) {
      return
    }
    lastAnnouncedWsId = s.activeWorkspaceId
    lastAnnouncedGroupId = s.focusedGroupId
    if (kws.connected()) {
      kws.announceClientCaps()
    }
  })
}

// Auto-wire on browser module load so the very first WS client_hello advertises capabilities
// and incoming client_action frames are handled immediately.
if (typeof window !== 'undefined') {
  wireKwsClientActions()
}
