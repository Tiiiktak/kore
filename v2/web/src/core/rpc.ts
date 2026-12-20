// Typed Kore v2.1 Control RPC Client.
// Every method & request payload strictly conforms to M3 `kore-daemon/src/api/rpc.rs`
// and `kore-proto/src/object_model.rs` (`#[serde(deny_unknown_fields)]`).

import type { SnapshotScope } from './eventStream.ts'
import {
  TERMINAL_SHELL_FLAVOR,
  canonicalPanelFlavor,
  isTerminalFlavor,
  type BlockListing,
  type BootstrapResponse,
  type EventScope,
  type FocusDirection,
  type FocusHistoryReverseResponse,
  type HostEntry,
  type LayerState,
  type LayoutSpec,
  type OwnMode,
  type PanelConfig,
  type PanelFlavorInput,
  type ProgramStatusRecord,
  type Rect,
  type ServerStatus,
  type SessionSummary,
  type SessionView,
  type Side,
  type SplitDirection,
  type UndoCloseResponse,
} from './protocol.ts'
import { koreWs } from './ws.ts'

function compact<T extends Record<string, unknown>>(obj: T): Partial<T> {
  const out: Record<string, unknown> = {}
  for (const [k, v] of Object.entries(obj)) {
    if (v !== undefined) out[k] = v
  }
  return out as Partial<T>
}

function cleanPanelConfig(cfg?: PanelConfig | null): PanelConfig | undefined {
  if (!cfg || typeof cfg !== 'object') return undefined
  const out: PanelConfig = {}
  for (const [k, v] of Object.entries(cfg)) {
    if (v !== undefined && v !== null && v !== '') out[k] = v
  }
  return Object.keys(out).length > 0 ? out : undefined
}

export function panelLayoutSpec(opts?: {
  flavor?: PanelFlavorInput
  label?: string
  cwd?: string
  command?: string[]
  provider?: string
  host?: string
  panel_config?: PanelConfig | null
}): LayoutSpec {
  const canonicalFlavor = canonicalPanelFlavor(opts?.flavor)
  const isTerm = isTerminalFlavor(canonicalFlavor)
  const blockOptions: Record<string, unknown> = {}
  if (isTerm) {
    if (opts?.cwd) blockOptions.cwd = opts.cwd
    if (opts?.command && opts.command.length > 0) blockOptions.command = opts.command
    if (opts?.provider) blockOptions.provider = opts.provider
  }
  const panelConfig = cleanPanelConfig(opts?.panel_config)

  return {
    block: compact({
      flavor: canonicalFlavor || TERMINAL_SHELL_FLAVOR,
      label: opts?.label,
      host: opts?.host,
      options: Object.keys(blockOptions).length > 0 ? blockOptions : undefined,
      panel_config: panelConfig,
    }) as {
      flavor: string
      label?: string
      host?: string
      options?: Record<string, unknown>
      panel_config?: PanelConfig
    },
  }
}

export function shellLayoutSpec(opts?: {
  label?: string
  cwd?: string
  command?: string[]
  provider?: string
  host?: string
  flavor?: string
  panel_config?: PanelConfig | null
}): LayoutSpec {
  return panelLayoutSpec(opts)
}

export const koreRpc = {
  // -------------------------------------------------------------------------
  // Session Lifecycle, Bootstrap & Views
  // -------------------------------------------------------------------------

  async sessionBootstrap(opts?: {
    event_scope?: EventScope
    attach_session_ids?: string[]
    preferred_session_id?: string
  }): Promise<{ payload: BootstrapResponse; seq: number }> {
    const body = compact({
      event_scope: opts?.event_scope ?? 'all',
      attach_session_ids: opts?.attach_session_ids,
      preferred_session_id: opts?.preferred_session_id,
    })
    const initialScopes: SnapshotScope[] = [{ kind: 'session_list' }, { kind: 'all_sessions' }]
    return koreWs.request<BootstrapResponse>('session.bootstrap', body, {
      snapshotScopes: initialScopes,
      resolveScopes: (resp) => {
        const scopes: SnapshotScope[] = [{ kind: 'session_list' }]
        if (resp?.selected_session?.session?.session_id) {
          scopes.push({ kind: 'session', sessionId: resp.selected_session.session.session_id })
        }
        for (const item of resp?.attached_sessions ?? []) {
          if (item?.session?.session_id) {
            scopes.push({ kind: 'session', sessionId: item.session.session_id })
          }
        }
        return scopes
      },
    })
  },

  async sessionAttach(session_id: string): Promise<{ client_id: string; view: SessionView }> {
    const res = await koreWs.request<{ client_id: string; view: SessionView }>(
      'session.attach',
      { session_id },
      { snapshotScopes: [{ kind: 'session', sessionId: session_id }] },
    )
    return res.payload
  },

  async sessionAttachAll(event_scope: EventScope = 'all'): Promise<{ sessions: SessionSummary[] }> {
    const res = await koreWs.request<{ sessions: SessionSummary[] }>(
      'session.attach_all',
      { event_scope },
      { snapshotScopes: [{ kind: 'session_list' }] },
    )
    return res.payload
  },

  async sessionDetach(session_id: string): Promise<void> {
    await koreWs.request('session.detach', { session_id })
  },

  async sessionView(session_id: string): Promise<SessionView> {
    const res = await koreWs.request<SessionView>('session.view', { session_id })
    return res.payload
  },

  async sessionList(): Promise<{ sessions: SessionSummary[] }> {
    const res = await koreWs.request<{ sessions: SessionSummary[] }>('session.list', {})
    return res.payload
  },

  async sessionCreate(opts?: {
    label?: string
    initial_windows?: Array<{ layout: LayoutSpec; window_label?: string }>
    idempotency_key?: string
  }): Promise<{
    session_id: string
    initial_windows: Array<{ window_id: string; block_ids: string[]; revision: number }>
  }> {
    const res = await koreWs.request<{
      session_id: string
      initial_windows: Array<{ window_id: string; block_ids: string[]; revision: number }>
    }>('session.create', compact(opts ?? {}))
    return res.payload
  },

  async sessionDestroy(session_id: string, undoable = true): Promise<void> {
    await koreWs.request('session.destroy', compact({ session_id, undoable }))
  },

  async sessionMove(session_id: string, before_session_id?: string): Promise<void> {
    await koreWs.request('session.move', compact({ session_id, before_session_id }))
  },

  async sessionSetLabel(session_id: string, label?: string): Promise<void> {
    await koreWs.request('session.set_label', compact({ session_id, label }))
  },

  async sessionListBlocks(session_id: string): Promise<{ blocks: BlockListing[] }> {
    const res = await koreWs.request<{ blocks: BlockListing[] }>('session.list_blocks', { session_id })
    return res.payload
  },

  // -------------------------------------------------------------------------
  // Window (Tab) Operations
  // -------------------------------------------------------------------------

  async windowCreate(opts: {
    session_id: string
    layout: LayoutSpec
    window_label?: string
    focus?: boolean
    idempotency_key?: string
  }): Promise<{ window_id: string; block_ids: string[]; revision: number }> {
    const res = await koreWs.request<{ window_id: string; block_ids: string[]; revision: number }>(
      'session.new_window',
      compact(opts),
    )
    return res.payload
  },

  async windowClose(opts: {
    session_id: string
    window_id?: string
    undoable?: boolean
  }): Promise<{ revision?: number }> {
    const res = await koreWs.request<{ revision?: number }>('session.close_window', compact(opts))
    return res.payload
  },

  async windowFocus(session_id: string, window_id: string): Promise<{ revision: number }> {
    const res = await koreWs.request<{ revision: number }>('session.focus_window', { session_id, window_id })
    return res.payload
  },

  async windowFocusNext(session_id: string, wrap = true): Promise<{ revision: number }> {
    const res = await koreWs.request<{ revision: number }>('session.focus_next_window', { session_id, wrap })
    return res.payload
  },

  async windowFocusPrevious(session_id: string, wrap = true): Promise<{ revision: number }> {
    const res = await koreWs.request<{ revision: number }>('session.focus_previous_window', {
      session_id,
      wrap,
    })
    return res.payload
  },

  async windowMove(opts: {
    session_id: string
    window_id: string
    before_window_id?: string
  }): Promise<{ revision: number }> {
    const res = await koreWs.request<{ revision: number }>('session.move_window', compact(opts))
    return res.payload
  },

  async windowSetLabel(session_id: string, window_id: string, label?: string): Promise<void> {
    await koreWs.request('session.set_window_label', compact({ session_id, window_id, label }))
  },

  async windowTransfer(opts: {
    session_id: string
    window_id: string
    to_session_id: string
    before_window_id?: string
    focus?: boolean
  }): Promise<{ revision: number; to_revision: number }> {
    const res = await koreWs.request<{ revision: number; to_revision: number }>(
      'session.transfer_window',
      compact(opts),
    )
    return res.payload
  },

  // -------------------------------------------------------------------------
  // Pane / Split / Block Placement Operations
  // -------------------------------------------------------------------------

  async paneSplit(opts: {
    session_id: string
    anchor_id?: string
    window_id?: string
    direction: SplitDirection
    side: Side
    layout: LayoutSpec
    ratio?: number
    focus?: boolean
    idempotency_key?: string
  }): Promise<{ anchor_id: string; block_ids: string[]; split_ids: string[]; revision: number }> {
    const res = await koreWs.request<{
      anchor_id: string
      block_ids: string[]
      split_ids: string[]
      revision: number
    }>('session.new_split', compact(opts))
    return res.payload
  },

  async paneClose(opts: {
    session_id: string
    block_id?: string
    window_id?: string
    keep_last?: boolean
    undoable?: boolean
  }): Promise<{ block_id: string; revision: number }> {
    const res = await koreWs.request<{ block_id: string; revision: number }>('block.close', compact(opts))
    return res.payload
  },

  async paneFocus(session_id: string, block_id: string): Promise<{ revision: number }> {
    const res = await koreWs.request<{ revision: number }>('session.focus_block', { session_id, block_id })
    return res.payload
  },

  async paneFocusDirection(
    session_id: string,
    direction: FocusDirection,
    wrap = false,
  ): Promise<{ revision: number }> {
    const res = await koreWs.request<{ revision: number }>('session.focus_direction', {
      session_id,
      direction,
      wrap,
    })
    return res.payload
  },

  async paneFocusNext(session_id: string, wrap = true): Promise<{ revision: number }> {
    const res = await koreWs.request<{ revision: number }>('session.focus_next_pane', { session_id, wrap })
    return res.payload
  },

  async paneFocusPrevious(session_id: string, wrap = true): Promise<{ revision: number }> {
    const res = await koreWs.request<{ revision: number }>('session.focus_previous_pane', {
      session_id,
      wrap,
    })
    return res.payload
  },

  async paneZoom(opts: {
    session_id: string
    block_id?: string
    window_id?: string
    zoom?: boolean
  }): Promise<{ block_id: string; zoomed: boolean; revision: number }> {
    const res = await koreWs.request<{ block_id: string; zoomed: boolean; revision: number }>(
      'session.zoom_block',
      compact(opts),
    )
    return res.payload
  },

  async paneMove(opts: {
    session_id: string
    block_id: string
    anchor_block_id: string
    direction?: SplitDirection
    side?: Side
    ratio?: number
  }): Promise<{ created_split_id: string; removed_split_id?: string; revision: number }> {
    const res = await koreWs.request<{ created_split_id: string; removed_split_id?: string; revision: number }>(
      'session.move_block',
      compact(opts),
    )
    return res.payload
  },

  async paneSwap(session_id: string, block_id: string, other_block_id: string): Promise<{ revision: number }> {
    const res = await koreWs.request<{ revision: number }>('session.swap_blocks', {
      session_id,
      block_id,
      other_block_id,
    })
    return res.payload
  },

  async paneResize(opts: {
    session_id: string
    direction: SplitDirection
    before_block_id: string
    after_block_id: string
    ratio: number
  }): Promise<{ revision: number }> {
    const res = await koreWs.request<{ revision: number }>('session.resize_pane', opts)
    return res.payload
  },

  async paneFloat(session_id: string, block_id: string, bounds: Rect): Promise<{ layer_id: string; revision: number }> {
    const res = await koreWs.request<{ layer_id: string; revision: number }>('session.float_block', {
      session_id,
      block_id,
      bounds,
    })
    return res.payload
  },

  async paneDetach(session_id: string, block_id: string): Promise<{ revision: number }> {
    const res = await koreWs.request<{ revision: number }>('session.detach_block', { session_id, block_id })
    return res.payload
  },

  async paneSetLabel(session_id: string, block_id: string, label?: string): Promise<void> {
    await koreWs.request('session.set_block_label', compact({ session_id, block_id, label }))
  },

  async paneSetConfig(opts: {
    session_id: string
    block_id: string
    panel_config: PanelConfig | null
    merge?: boolean
  }): Promise<{ revision?: number }> {
    const res = await koreWs.request<{ revision?: number }>(
      'session.set_block_config',
      compact({
        session_id: opts.session_id,
        block_id: opts.block_id,
        panel_config: opts.panel_config,
        merge: opts.merge,
      }),
    )
    return res.payload
  },

  async blockCreate(opts: {
    session_id: string
    flavor?: PanelFlavorInput
    label?: string
    host?: string
    panel_config?: PanelConfig | null
    options?: Record<string, unknown>
  }): Promise<{ block_id: string; revision?: number }> {
    const res = await koreWs.request<{ block_id: string; revision?: number }>(
      'session.new_block',
      compact({
        session_id: opts.session_id,
        flavor: canonicalPanelFlavor(opts.flavor),
        label: opts.label,
        host: opts.host,
        panel_config: cleanPanelConfig(opts.panel_config),
        options: opts.options,
      }),
    )
    return res.payload
  },

  async paneOwn(session_id: string, block_ids: string[], mode: OwnMode = 'take'): Promise<void> {
    await koreWs.request('session.own_block', compact({ session_id, block_ids, mode }))
  },

  async paneDisown(session_id: string, block_ids: string[]): Promise<void> {
    await koreWs.request('session.disown_block', { session_id, block_ids })
  },

  // -------------------------------------------------------------------------
  // Floating Layer Operations (`session.*_layer`)
  // -------------------------------------------------------------------------

  async layerCreate(opts: {
    session_id: string
    bounds: Rect
    layout: LayoutSpec
    focus?: boolean
    window_id?: string
    idempotency_key?: string
  }): Promise<{ layer_id: string; block_ids: string[]; revision: number }> {
    const res = await koreWs.request<{ layer_id: string; block_ids: string[]; revision: number }>(
      'session.new_layer',
      compact(opts),
    )
    return res.payload
  },

  async layerClose(session_id: string, layer_id: string): Promise<{ revision: number }> {
    const res = await koreWs.request<{ revision: number }>('session.close_layer', { session_id, layer_id })
    return res.payload
  },

  async layerRaise(
    session_id: string,
    layer_id: string,
    relative_layer_id?: string,
  ): Promise<{ revision: number }> {
    const res = await koreWs.request<{ revision: number }>(
      'session.raise_layer',
      compact({ session_id, layer_id, relative_layer_id }),
    )
    return res.payload
  },

  async layerLower(
    session_id: string,
    layer_id: string,
    relative_layer_id?: string,
  ): Promise<{ revision: number }> {
    const res = await koreWs.request<{ revision: number }>(
      'session.lower_layer',
      compact({ session_id, layer_id, relative_layer_id }),
    )
    return res.payload
  },

  async layerResize(session_id: string, layer_id: string, bounds: Rect): Promise<{ revision: number }> {
    const res = await koreWs.request<{ revision: number }>('session.resize_layer', {
      session_id,
      layer_id,
      bounds,
    })
    return res.payload
  },

  async layerSetState(
    session_id: string,
    layer_id: string,
    state: LayerState,
    focus?: boolean,
  ): Promise<{ revision: number }> {
    const res = await koreWs.request<{ revision: number }>(
      'session.set_layer_state',
      compact({ session_id, layer_id, state, focus }),
    )
    return res.payload
  },

  // -------------------------------------------------------------------------
  // Undo-Close, Focus History, Block Methods, Hosts & Server
  // -------------------------------------------------------------------------

  async undoClose(): Promise<UndoCloseResponse> {
    const res = await koreWs.request<UndoCloseResponse>('client.undo_close', {})
    return res.payload
  },

  async focusHistoryReverse(opts?: {
    cursor?: number
    session_id?: string
    window_id?: string
    not_session_id?: string
    not_window_id?: string
  }): Promise<FocusHistoryReverseResponse> {
    const res = await koreWs.request<FocusHistoryReverseResponse>('focus_history.reverse', compact(opts ?? {}))
    return res.payload
  },

  async blockMethod<T = unknown>(opts: {
    session_id: string
    block_id: string
    method: string
    args?: Record<string, unknown>
    client_seq?: number
  }): Promise<T> {
    const res = await koreWs.request<T>('block.method', compact(opts))
    return res.payload
  },

  async blockEvent(opts: {
    session_id: string
    block_id: string
    event: { type: string; payload?: Record<string, unknown> }
    client_seq?: number
  }): Promise<void> {
    await koreWs.request('block.event', compact(opts))
  },

  async terminalProgramStatus(
    session_id: string,
    block_id: string,
  ): Promise<{ records?: ProgramStatusRecord[] }> {
    return koreRpc.blockMethod<{ records?: ProgramStatusRecord[] }>({
      session_id,
      block_id,
      method: 'program_status',
    })
  },

  async clientReply(call_id: string, result?: unknown, error?: string): Promise<void> {
    await koreWs.request('client.reply', compact({ call_id, result, error }))
  },

  async hostsList(): Promise<{ hosts: HostEntry[]; hash?: string }> {
    const res = await koreWs.request<{ hosts: HostEntry[]; hash?: string }>('hosts.list', {})
    return res.payload
  },

  async hostsPut(host: HostEntry): Promise<{ host: HostEntry; hash: string }> {
    const res = await koreWs.request<{ host: HostEntry; hash: string }>('hosts.put', { host })
    return res.payload
  },

  async hostsRemove(id: string): Promise<{ removed: boolean; hash: string }> {
    const res = await koreWs.request<{ removed: boolean; hash: string }>('hosts.remove', { id })
    return res.payload
  },

  async serverStatus(): Promise<ServerStatus> {
    const res = await koreWs.request<ServerStatus>('server.status', {})
    return res.payload
  },
}
