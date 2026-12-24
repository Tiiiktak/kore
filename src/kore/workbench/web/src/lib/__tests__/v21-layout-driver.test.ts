import { describe, it } from 'node:test'
import assert from 'node:assert/strict'
import {
  createV21LayoutDriver,
  extractSplitBoundaryBlocks,
  normalizeFloatBounds,
  planCloseTabsRpc,
} from '../v21-layout-driver.ts'
import { reconcileSessionView } from '../v21-layout-bridge.ts'
import type {
  BrowserPaneTab,
  FilesPaneTab,
  FloatingPaneItem,
  PaneSplitNode,
  PaneState,
  PaneTab,
  TabGroup,
  TerminalPaneTab,
  Workspace,
} from '../pane/types.ts'

function termTab(id: string, blockId: string, ephemeral = false): TerminalPaneTab {
  return {
    id,
    kind: 'terminal',
    blockId,
    node_ip: '127.0.0.1',
    name: `kore-${id}`,
    writable: true,
    ephemeral,
  }
}

function browserTab(id: string, url: string, blockId?: string): BrowserPaneTab {
  return { id, kind: 'browser', url, ...(blockId ? { blockId } : {}) }
}

function filesTab(id: string, path: string, blockId?: string, selectedFile?: string): FilesPaneTab {
  return {
    id,
    kind: 'files',
    node_ip: '127.0.0.1',
    root: path,
    path,
    ...(selectedFile ? { selectedFile } : {}),
    ...(blockId ? { blockId } : {}),
  }
}

async function tick(ms = 15): Promise<void> {
  await new Promise((r) => setTimeout(r, ms))
}

describe('v21-layout-driver pure helpers', () => {
  it('planCloseTabsRpc detaches persistent terminals and closes browser/files/ephemeral blocks', () => {
    const ops = planCloseTabsRpc('session:s1', [
      termTab('t1', 'block:term1', false),
      termTab('t2', 'block:ephem1', true),
      browserTab('t3', 'http://localhost:8489/', 'block:b1'),
      filesTab('t4', '/tmp', 'block:f1'),
      termTab('t5', 'block:term1', false), // duplicate block_id deduped
    ])
    assert.deepEqual(ops, [
      { method: 'session.detach_block', params: { session_id: 'session:s1', block_id: 'block:term1' } },
      { method: 'block.close', params: { session_id: 'session:s1', block_id: 'block:ephem1' } },
      { method: 'block.close', params: { session_id: 'session:s1', block_id: 'block:b1' } },
      { method: 'block.close', params: { session_id: 'session:s1', block_id: 'block:f1' } },
    ])
  })

  it('normalizeFloatBounds strictly satisfies Rust BoundsInput::validate invariants', () => {
    const cases = [
      { x: 100, y: 80, w: 640, h: 400 },
      { x: -50, y: -20, w: 5000, h: 5000 },
      { x: 1200, y: 780, w: 400, h: 300 },
      { x: 0, y: 0, w: 10, h: 10 },
    ]
    for (const c of cases) {
      const [x, y, w, h] = normalizeFloatBounds(c, { vw: 1280, vh: 800 })
      assert.ok(Number.isFinite(x) && Number.isFinite(y) && Number.isFinite(w) && Number.isFinite(h))
      assert.ok(w > 0 && h > 0, `w/h must be >0: ${[x, y, w, h]}`)
      assert.ok(x >= 0 && y >= 0, `x/y must be >=0: ${[x, y, w, h]}`)
      assert.ok(x + w <= 1.000001 && y + h <= 1.000001, `must fit in [0,1]: ${[x, y, w, h]}`)
    }
  })

  it('extractSplitBoundaryBlocks picks exact boundary leaf blocks across nested splits', () => {
    const root: PaneSplitNode = {
      type: 'split',
      id: 's_outer',
      dir: 'row',
      ratio: 0.6,
      a: { type: 'group', groupId: 'g1' },
      b: {
        type: 'split',
        id: 's_inner',
        dir: 'col',
        ratio: 0.5,
        a: { type: 'group', groupId: 'g2' },
        b: { type: 'group', groupId: 'g3' },
      },
    }
    const groups: Record<string, TabGroup> = {
      g1: { id: 'g1', tabIds: ['t1'], activeTabId: 't1' },
      g2: { id: 'g2', tabIds: ['t2'], activeTabId: 't2' },
      g3: { id: 'g3', tabIds: ['t3'], activeTabId: 't3' },
    }
    const tabs: Record<string, PaneTab> = {
      t1: termTab('t1', 'block:a'),
      t2: filesTab('t2', '/tmp', 'block:b'),
      t3: termTab('t3', 'block:c'),
    }

    assert.deepEqual(extractSplitBoundaryBlocks(root, groups, tabs, 's_outer'), {
      direction: 'horizontal',
      beforeBlockId: 'block:a',
      afterBlockId: 'block:b',
    })
    assert.deepEqual(extractSplitBoundaryBlocks(root, groups, tabs, 's_inner'), {
      direction: 'vertical',
      beforeBlockId: 'block:b',
      afterBlockId: 'block:c',
    })
  })
})

describe('V21LayoutDriver queue, dynamic ID stamping, debounce, and error recovery', () => {
  it('executes rapid close + float->drag->minimize->close chains strictly FIFO with minted layer_id', async () => {
    const calls: Array<{ method: string; params: Record<string, unknown> }> = []
    const stampedLayers: Array<{ floatingId: string; layerId: string; sessionId: string }> = []
    const drained: Array<{ sid: string; lastRevision: number; hadError: boolean }> = []
    let rev = 10

    const driver = createV21LayoutDriver({
      debounceMs: 25,
      getViewport: () => ({ vw: 1000, vh: 800 }),
      callRpc: async (method, params) => {
        calls.push({ method, params })
        await tick(5)
        rev += 1
        if (method === 'session.float_block') {
          return { layer_id: 'layer:minted1', revision: rev }
        }
        return { revision: rev }
      },
      onStampFloatLayer: (floatingId, layerId, sessionId) => {
        stampedLayers.push({ floatingId, layerId, sessionId })
      },
      onQueueDrained: (sid, info) => {
        drained.push({ sid, ...info })
      },
    })

    const bTab = browserTab('tb1', 'http://127.0.0.1:8489/', 'block:b1')
    driver.syncFloatTab('session:s1', bTab, 'flt_1', { x: 100, y: 80, w: 500, h: 400 })
    assert.equal(driver.isSessionBusy('session:s1'), true)

    // Immediately drag, minimize, and close BEFORE session.float_block resolves!
    const fltItem: FloatingPaneItem = {
      id: 'flt_1',
      tab: bTab,
      v21SessionId: 'session:s1',
      x: 200,
      y: 160,
      w: 600,
      h: 400,
      minimized: false,
      corner: 'bottom-right',
      zIndex: 35,
    }
    driver.syncFloatingBounds(fltItem, { immediate: true })
    driver.syncFloatingState(fltItem, true)
    driver.syncCloseFloating(fltItem)

    await tick(60)
    assert.equal(driver.isSessionBusy('session:s1'), false)
    assert.deepEqual(
      calls.map((c) => c.method),
      ['session.float_block', 'session.resize_layer', 'session.set_layer_state', 'block.close'],
    )
    assert.equal(calls[1].params.layer_id, 'layer:minted1')
    assert.deepEqual(calls[1].params.bounds, [0.2, 0.2, 0.6, 0.5])
    assert.equal(calls[2].params.layer_id, 'layer:minted1')
    assert.equal(calls[2].params.state, 'minimized')
    assert.equal(calls[3].params.block_id, 'block:b1')
    assert.deepEqual(stampedLayers, [
      { floatingId: 'flt_1', layerId: 'layer:minted1', sessionId: 'session:s1' },
    ])
    assert.equal(drained.length, 1)
    assert.equal(drained[0].hadError, false)
    assert.equal(drained[0].lastRevision, 14)
  })

  it('stamps newly created split block_id so immediate config update & close succeed', async () => {
    const calls: Array<{ method: string; params: Record<string, unknown> }> = []
    const stampedBlocks: Array<{ tabId: string; blockId: string }> = []
    let rev = 1

    const driver = createV21LayoutDriver({
      debounceMs: 0,
      getViewport: () => ({ vw: 1280, vh: 800 }),
      callRpc: async (method, params) => {
        calls.push({ method, params })
        rev += 1
        if (method === 'session.new_split') {
          return { block_ids: ['block:new_browser'], split_ids: ['split:s1'], revision: rev }
        }
        return { revision: rev }
      },
      onStampBlockId: (tabId, blockId) => {
        stampedBlocks.push({ tabId, blockId })
      },
    })

    const anchor = termTab('t1', 'block:anchor')
    const newB = browserTab('t_new', 'http://127.0.0.1:8489/')
    driver.syncCreateSplitTab('session:s1', anchor, newB, 'row', 'after', { focus: true })
    driver.syncTabConfig('session:s1', { ...newB, url: 'http://127.0.0.1:8489/docs' }, { immediate: true })
    driver.syncCloseTabs('session:s1', [newB])

    await tick(30)
    assert.deepEqual(
      calls.map((c) => c.method),
      ['session.new_split', 'session.set_block_config', 'block.close'],
    )
    assert.equal(calls[0].params.flavor, 'browser')
    assert.equal(calls[1].params.block_id, 'block:new_browser')
    assert.deepEqual(calls[1].params.panel_config, { url: 'http://127.0.0.1:8489/docs' })
    assert.equal(calls[2].params.block_id, 'block:new_browser')
    assert.deepEqual(stampedBlocks, [{ tabId: 't_new', blockId: 'block:new_browser' }])
  })

  it('coalesces continuous split drags and flushes immediately on pointer-up', async () => {
    const calls: Array<{ method: string; params: Record<string, unknown> }> = []
    const driver = createV21LayoutDriver({
      debounceMs: 200,
      getViewport: () => ({ vw: 1280, vh: 800 }),
      callRpc: async (method, params) => {
        calls.push({ method, params })
        return { revision: 5 }
      },
    })

    const root: PaneSplitNode = {
      type: 'split',
      id: 's1',
      dir: 'row',
      ratio: 0.5,
      a: { type: 'group', groupId: 'g1' },
      b: { type: 'group', groupId: 'g2' },
    }
    const groups: Record<string, TabGroup> = {
      g1: { id: 'g1', tabIds: ['t1'], activeTabId: 't1' },
      g2: { id: 'g2', tabIds: ['t2'], activeTabId: 't2' },
    }
    const tabs: Record<string, PaneTab> = {
      t1: termTab('t1', 'block:a'),
      t2: browserTab('t2', 'http://localhost:8489/', 'block:b'),
    }

    driver.syncSplitResize('session:s1', root, groups, tabs, 's1', 0.55)
    driver.syncSplitResize('session:s1', root, groups, tabs, 's1', 0.62)
    driver.syncSplitResize('session:s1', root, groups, tabs, 's1', 0.71)
    assert.equal(driver.isSessionBusy('session:s1'), true)
    assert.equal(calls.length, 0)

    driver.flush('session:s1')
    await tick(20)
    assert.equal(calls.length, 1)
    assert.equal(calls[0].method, 'session.resize_pane')
    assert.equal(calls[0].params.ratio, 0.71)
    assert.equal(calls[0].params.direction, 'horizontal')
    assert.equal(calls[0].params.before_block_id, 'block:a')
    assert.equal(calls[0].params.after_block_id, 'block:b')
  })

  it('reports hadError=true on RPC failure and supports closeWorkspace / rename / zoom / swap', async () => {
    const calls: Array<{ method: string; params: Record<string, unknown> }> = []
    const drained: Array<{ hadError: boolean }> = []
    const driver = createV21LayoutDriver({
      debounceMs: 0,
      getViewport: () => ({ vw: 1280, vh: 800 }),
      callRpc: async (method, params) => {
        calls.push({ method, params })
        if (method === 'session.zoom_block') throw new Error('simulated RPC error')
        return { revision: 99 }
      },
      onQueueDrained: (_sid, info) => drained.push({ hadError: info.hadError }),
    })

    const ws: Workspace = {
      id: 'ws1',
      v21SessionId: 'session:s1',
      v21WindowId: 'window:w1',
      node_ip: '127.0.0.1',
      cwd: '~',
      layout: {
        root: { type: 'group', groupId: 'g1' },
        groups: { g1: { id: 'g1', tabIds: ['t1'], activeTabId: 't1' } },
        tabs: { t1: termTab('t1', 'block:t1') },
        focusedGroupId: 'g1',
        zoomedGroupId: null,
      },
      createdAt: 1,
      updatedAt: 1,
    }

    driver.syncRenameWorkspace('session:s1', 'window:w1', 'My Renamed Win')
    driver.syncSwapBlocks('session:s1', termTab('t1', 'block:t1'), browserTab('t2', 'http://a', 'block:b1'))
    driver.syncZoom('session:s1', 'window:w1', termTab('t1', 'block:t1'), null)
    driver.syncCloseWorkspace(ws, [termTab('t1', 'block:t1'), browserTab('t2', 'http://a', 'block:b1')])

    await tick(30)
    assert.deepEqual(
      calls.map((c) => c.method),
      [
        'session.set_window_label',
        'session.swap_blocks',
        'session.zoom_block',
        'session.detach_block',
        'block.close',
      ],
    )
    assert.equal(drained.length, 1)
    assert.equal(drained[0].hadError, true)
  })
})

describe('reconcileSessionView bootstrap zoom & authoritative window label', () => {
  it('restores server zoomed_block_id and authoritative window label on bootstrap reload', () => {
    const emptyWs: Workspace = {
      id: 'ws1',
      title: 'Old Local Title',
      v21SessionId: 'session:s1',
      v21WindowId: 'window:w1',
      node_ip: '127.0.0.1',
      cwd: '~',
      layout: {
        root: { type: 'group', groupId: 'g1' },
        groups: { g1: { id: 'g1', tabIds: [], activeTabId: null } },
        tabs: {},
        focusedGroupId: 'g1',
        zoomedGroupId: null,
      },
      createdAt: 1,
      updatedAt: 1,
    }
    const prev: PaneState = {
      ...emptyWs.layout,
      workspaces: { ws1: emptyWs },
      workspaceOrder: ['ws1'],
      activeWorkspaceId: 'ws1',
      dismissedSessions: [],
      mainMode: 'workbench',
      leftOpen: true,
      leftWidth: 264,
      dockPosition: 'left',
      chromeVisibility: 'always',
      paneHeaderVisibility: 'always',
      density: 'comfortable',
      autoBalance: true,
      fillProgramColors: 'auto',
      fillIncludeHeader: false,
      floatingPanes: [],
      pausedHosts: [],
    }
    const res = reconcileSessionView(
      prev,
      {
        revision: 42,
        session_id: 'session:s1',
        active_window_id: 'window:w1',
        windows: [
          {
            window_id: 'window:w1',
            label: 'Server Renamed Window',
            focused_block_id: 'block:b1',
            zoomed_block_id: 'block:b2',
            layers: [
              {
                layer_id: 'layer:t1',
                kind: 'tiled',
                blocks: [
                  { block_id: 'block:b1', creator_name: 'kore.terminal', flavor: 'kore.terminal.shell', label: 't1' },
                  { block_id: 'block:b2', creator_name: 'kore.browser', flavor: 'browser', panel_config: { url: 'http://127.0.0.1:8489/' } },
                ],
                layout: {
                  split: {
                    direction: 'horizontal',
                    ratio: 0.7,
                    before: { block_id: 'block:b1' },
                    after: { block_id: 'block:b2' },
                  },
                },
              },
            ],
          },
        ],
      },
      null,
      { applyFocus: false, isBootstrap: true },
    )
    const wsAfter = res.state.workspaces[res.state.activeWorkspaceId]
    assert.equal(wsAfter.title, 'Server Renamed Window')
    assert.ok(wsAfter.layout.zoomedGroupId, 'bootstrap must restore server zoomed_block_id')
    const zoomedTabId = wsAfter.layout.groups[wsAfter.layout.zoomedGroupId!].activeTabId!
    assert.equal(wsAfter.layout.tabs[zoomedTabId].kind, 'browser')
  })
})
