import { resolvePanelKind, type BlockView, type PanelKind } from '@/core/protocol'
import type { BlockRuntimeMeta } from '@/core/objectModel'
import type { PaneTab, SessionBlock } from '@/core/types'

export function blockToPaneTab(opts: {
  block: BlockView | undefined
  blockId: string
  live: SessionBlock | null
  meta?: BlockRuntimeMeta
  fallbackNodeIp?: string
}): { tab: PaneTab; panelKind: PanelKind } {
  const { block, blockId, live, meta, fallbackNodeIp = '' } = opts
  const kind = resolvePanelKind(block)
  const paneId = `pane-${blockId}`
  const cfg = block?.panel_config ?? undefined
  const cfgNodeIp = typeof cfg?.node_ip === 'string' && cfg.node_ip ? cfg.node_ip : ''
  const resolvedNodeIp = cfgNodeIp || live?.node_ip || block?.node_id || fallbackNodeIp

  if (kind === 'file') {
    const path = (typeof cfg?.path === 'string' && cfg.path.trim()) || meta?.pwd || '~'
    const selectedFile =
      typeof cfg?.selected_file === 'string' && cfg.selected_file.trim()
        ? cfg.selected_file.trim()
        : undefined
    return {
      panelKind: 'file',
      tab: {
        id: paneId,
        kind: 'files',
        node_ip: resolvedNodeIp,
        root: path,
        path,
        selectedFile,
      },
    }
  }

  if (kind === 'browser') {
    const url = typeof cfg?.url === 'string' ? cfg.url : ''
    return {
      panelKind: 'browser',
      tab: {
        id: paneId,
        kind: 'browser',
        node_ip: resolvedNodeIp,
        url,
      },
    }
  }

  return {
    panelKind: kind,
    tab: {
      id: paneId,
      kind: 'terminal',
      node_ip: resolvedNodeIp,
      name: live?.name ?? blockId,
      entity_id: blockId,
      cwd: meta?.pwd || live?.live_cwd || live?.cwd || '',
      label: meta?.title || block?.label || live?.title || blockId.slice(0, 12),
      provider: live?.detected_provider || live?.provider,
      ephemeral: live?.ephemeral,
    },
  }
}
