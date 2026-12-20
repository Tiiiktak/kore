// Kore v2.1 Control Stream Synchronizer & Action Helpers.
// Bridges `koreWs` (welcome + ordered events) and `koreRpc` into `ObjectModelState`.

import {
  applyBootstrap,
  applyControlEvent,
  applySessionView,
  findBlockLocation,
  getActiveSessionView,
  getActiveWindowView,
  getTiledLayer,
  type ObjectModelState,
} from './objectModel'
import type {
  DesktopNotificationPayload,
  LayerState,
  PanelConfig,
  PanelFlavorInput,
  Rect,
  SplitDirection,
} from './protocol'
import { koreRpc, panelLayoutSpec } from './rpc'

export interface SyncCallbacks {
  getModel: () => ObjectModelState
  setModel: (next: ObjectModelState) => void
  onReady?: () => void
  onNotification?: (note: DesktopNotificationPayload) => void
  onPromptRequested?: (callId: string, prompt: Record<string, unknown>) => void
  onPromptEnded?: (callId: string) => void
}

const pendingViewFetches = new Set<string>()
let bootstrapInFlight: Promise<void> | null = null

export async function runV21Bootstrap(cb: SyncCallbacks): Promise<void> {
  if (bootstrapInFlight) return bootstrapInFlight
  bootstrapInFlight = (async () => {
    try {
      const { payload: boot } = await koreRpc.sessionBootstrap({ event_scope: 'all' })
      let next = applyBootstrap(cb.getModel(), boot)
      cb.setModel(next)

      // Fetch views for any listed session not yet attached in bootstrap
      const missingIds = next.sessions
        .map((s) => s.session_id)
        .filter((sid) => !(sid in next.views))

      const [hostsRes, ...attachedRes] = await Promise.allSettled([
        koreRpc.hostsList(),
        ...missingIds.map((sid) => koreRpc.sessionAttach(sid)),
      ])

      next = cb.getModel()
      if (hostsRes.status === 'fulfilled' && Array.isArray(hostsRes.value.hosts)) {
        next = { ...next, hosts: hostsRes.value.hosts }
      }
      for (const r of attachedRes) {
        if (r.status === 'fulfilled' && r.value?.view) {
          next = applySessionView(next, r.value.view)
        }
      }
      cb.setModel(next)
      cb.onReady?.()
    } catch {
      // Daemon may be older or unreachable; keep existing state without crashing.
    } finally {
      bootstrapInFlight = null
    }
  })()
  return bootstrapInFlight
}

export function scheduleSessionViewFetch(sessionId: string, cb: SyncCallbacks): void {
  if (!sessionId || pendingViewFetches.has(sessionId)) return
  pendingViewFetches.add(sessionId)
  void koreRpc
    .sessionView(sessionId)
    .then((view) => {
      if (view?.session_id) {
        cb.setModel(applySessionView(cb.getModel(), view))
      }
    })
    .catch(() => undefined)
    .finally(() => {
      pendingViewFetches.delete(sessionId)
    })
}

export function handleIncomingControlEvent(
  eventPayload: Parameters<typeof applyControlEvent>[1],
  gapDetected: boolean,
  cb: SyncCallbacks,
): void {
  if (gapDetected) {
    void runV21Bootstrap(cb)
    return
  }

  if (eventPayload.type === 'client_prompt_requested') {
    const p = eventPayload.payload as { call_id?: string; prompt?: Record<string, unknown> }
    if (p?.call_id && p.prompt) cb.onPromptRequested?.(p.call_id, p.prompt)
    return
  }
  if (eventPayload.type === 'client_prompt_ended') {
    const p = eventPayload.payload as { call_id?: string }
    if (p?.call_id) cb.onPromptEnded?.(p.call_id)
    return
  }

  const res = applyControlEvent(cb.getModel(), eventPayload)
  cb.setModel(res.model)

  if (res.desktopNotification) {
    cb.onNotification?.(res.desktopNotification)
  }

  for (const sid of res.staleSessionIds) {
    scheduleSessionViewFetch(sid, cb)
  }
}

export function defaultFloatingBounds(existingFloatingCount: number): Rect {
  const offset = (existingFloatingCount % 4) * 0.04
  const x = Math.min(0.45, 0.16 + offset)
  const y = Math.min(0.35, 0.12 + offset)
  return [x, y, 0.56, 0.62]
}

export async function v21SplitBlock(
  model: ObjectModelState,
  opts: {
    direction: SplitDirection
    anchorBlockId?: string
    flavor?: PanelFlavorInput
    panelConfig?: PanelConfig
    cwd?: string
    host?: string
    provider?: string
    command?: string[]
    label?: string
  },
  cb: SyncCallbacks,
): Promise<boolean> {
  const loc = opts.anchorBlockId ? findBlockLocation(model, opts.anchorBlockId) : null
  const activeSv = loc ? model.views[loc.sessionId] : getActiveSessionView(model)
  if (!activeSv) return false
  const activeWin = loc
    ? activeSv.windows.find((w) => w.window_id === loc.windowId) ?? null
    : getActiveWindowView(model)
  const anchorId = opts.anchorBlockId ?? activeWin?.focused_block_id ?? undefined
  const layout = panelLayoutSpec({
    flavor: opts.flavor,
    panel_config: opts.panelConfig,
    cwd: opts.cwd,
    host: opts.host,
    provider: opts.provider,
    command: opts.command,
    label: opts.label,
  })
  await koreRpc.paneSplit({
    session_id: activeSv.session_id,
    anchor_id: anchorId,
    window_id: anchorId ? undefined : activeWin?.window_id,
    direction: opts.direction,
    side: 'after',
    layout,
    focus: true,
  })
  scheduleSessionViewFetch(activeSv.session_id, cb)
  return true
}

export async function v21UnfloatBlock(
  model: ObjectModelState,
  sessionId: string,
  blockId: string,
  cb: SyncCallbacks,
): Promise<boolean> {
  const sv = model.views[sessionId]
  if (!sv) return false
  const win = sv.windows.find((w) => w.layers.some((l) => l.blocks.some((b) => b.block_id === blockId)))
  if (!win) return false
  const tiled = getTiledLayer(win)
  const tiledAnchor = tiled?.blocks[0]?.block_id
  if (!tiledAnchor || tiledAnchor === blockId) return false
  await koreRpc.paneMove({
    session_id: sessionId,
    block_id: blockId,
    anchor_block_id: tiledAnchor,
    direction: 'horizontal',
    side: 'after',
  })
  scheduleSessionViewFetch(sessionId, cb)
  return true
}

export async function v21SetLayerState(
  sessionId: string,
  layerId: string,
  state: LayerState,
  focus: boolean | undefined,
  cb: SyncCallbacks,
): Promise<void> {
  await koreRpc.layerSetState(sessionId, layerId, state, focus)
  scheduleSessionViewFetch(sessionId, cb)
}
