import { describe, it } from 'node:test'
import assert from 'node:assert/strict'
import {
  buildClientReplyFrame,
  classifyBlockKind,
  collectStaleSessionIds,
  computeShouldApplyFocus,
  extractFocusSnapshot,
  findTerminalSessionMatch,
  matchesTerminalSession,
  normalizeClientPromptRequest,
  normalizePanelUrl,
  parseAppOpenArgs,
  parseV21EventFrame,
  patchBlockConfig,
  reconcileSessionView,
  removeSessionFromPaneState,
  type V21BootstrapPayload,
  type V21SessionView,
} from '../v21-layout-bridge.ts'
import { buildControlHelloFrame, classifyControlEvent } from '../term/protocol-state.ts'
import type { PaneState, Workspace } from '../pane/types.ts'
import type { Roster } from '../types.ts'

function makeBaseState(opts?: {
  mainMode?: 'workbench' | 'overview'
  zoomed?: boolean
}): PaneState {
  const termTab = {
    id: 't1',
    kind: 'terminal' as const,
    blockId: 'block:11111111-1111-1111-1111-111111111111',
    node_ip: '10.0.0.1',
    name: 'kore-main',
    label: 'main',
    writable: true,
    runtime: 'native-pty',
    cwd: '/workspace',
  }
  const ws: Workspace = {
    id: 'ws1',
    node_ip: '10.0.0.1',
    cwd: '/workspace',
    layout: {
      root: { type: 'group', groupId: 'g1' },
      groups: { g1: { id: 'g1', tabIds: ['t1'], activeTabId: 't1' } },
      tabs: { t1: termTab },
      focusedGroupId: 'g1',
      zoomedGroupId: opts?.zoomed ? 'g1' : null,
    },
    createdAt: 1000,
    updatedAt: 1000,
  }
  return {
    ...ws.layout,
    workspaces: { ws1: ws },
    workspaceOrder: ['ws1'],
    activeWorkspaceId: 'ws1',
    dismissedSessions: [],
    mainMode: opts?.mainMode ?? 'workbench',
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
}

const SAMPLE_ROSTER: Roster = {
  ok: true,
  prefix: 'kore-',
  nodes: [{ node_ip: '10.0.0.1', self: true, hostname: 'devbox' }],
  sessions: [
    {
      name: 'kore-main',
      node_ip: '10.0.0.1',
      state: 'idle',
      writable: true,
      cwd: '/workspace',
      live_cwd: '/workspace/app',
      entity_id: 'block:11111111-1111-1111-1111-111111111111',
      provider: 'claude',
      runtime: 'native-pty',
    },
  ],
}

describe('v2.1 polymorphic block classification & URL normalization', () => {
  it('recognizes both canonical daemon and PRD flavor/creator names', () => {
    assert.equal(classifyBlockKind({ creator_name: 'kore.terminal', flavor: 'kore.terminal.shell' }), 'terminal')
    assert.equal(classifyBlockKind({ creator_name: 'kore.browser', flavor: 'browser' }), 'browser')
    assert.equal(classifyBlockKind({ creator_name: '', flavor: 'kore.browser.view' }), 'browser')
    assert.equal(classifyBlockKind({ creator_name: 'kore.file', flavor: 'file' }), 'files')
    assert.equal(classifyBlockKind({ creator_name: '', flavor: 'kore.file.browser' }), 'files')
  })

  it('normalizes panel URLs consistently with normUrl and rejects unsafe schemes', () => {
    assert.equal(normalizePanelUrl('5173'), 'http://localhost:5173/')
    assert.equal(normalizePanelUrl(':8427/report'), 'http://localhost:8427/report')
    assert.equal(normalizePanelUrl('localhost:3000/app'), 'http://localhost:3000/app')
    assert.equal(normalizePanelUrl('http://10.0.0.1:8427/report'), 'http://10.0.0.1:8427/report')
    assert.equal(normalizePanelUrl('javascript:alert(1)'), '')
    assert.equal(normalizePanelUrl('javascript://foo/%0aalert(1)'), '')
    assert.equal(normalizePanelUrl('data:text/html,hi'), '')
    assert.equal(normalizePanelUrl(''), '')
  })
})

describe('reconcileSessionView: BrowserView, FilesView, 4-way split, floating, zero-unmount', () => {
  it('reconciles tiled 4-way split with Terminal + BrowserView + FilesView and floating layer while preserving mounted terminal tab', () => {
    const initial = makeBaseState()
    const view: V21SessionView = {
      revision: 5,
      session_id: 'session:aaaa',
      label: 'default',
      active_window_id: 'window:w1',
      windows: [
        {
          window_id: 'window:w1',
          label: 'Work',
          focused_block_id: 'block:11111111-1111-1111-1111-111111111111',
          layers: [
            {
              layer_id: 'layer:tiled1',
              kind: 'tiled',
              bounds: [0, 0, 1, 1],
              layout: {
                split: {
                  split_id: 'split:root',
                  direction: 'horizontal',
                  ratio: 0.4,
                  before: { block_id: 'block:11111111-1111-1111-1111-111111111111' },
                  after: {
                    split: {
                      split_id: 'split:right',
                      direction: 'vertical',
                      ratio: 0.6,
                      before: { block_id: 'block:browser1' },
                      after: { block_id: 'block:files1' },
                    },
                  },
                },
              },
              blocks: [
                {
                  block_id: 'block:11111111-1111-1111-1111-111111111111',
                  creator_name: 'kore.terminal',
                  flavor: 'kore.terminal.shell',
                  label: 'main',
                },
                {
                  block_id: 'block:browser1',
                  creator_name: 'kore.browser',
                  flavor: 'kore.browser.view',
                  label: 'Preview',
                  panel_config: { url: '8427/report/index.html' },
                },
                {
                  block_id: 'block:files1',
                  creator_name: 'kore.file',
                  flavor: 'kore.file.browser',
                  label: 'Repo',
                  panel_config: {
                    node_ip: '10.0.0.1',
                    root: '/workspace',
                    path: '/workspace/src',
                    selected_file: '/workspace/src/main.ts',
                  },
                },
              ],
            },
            {
              layer_id: 'layer:float1',
              kind: 'floating',
              bounds: [0.2, 0.15, 0.5, 0.6],
              blocks: [
                {
                  block_id: 'block:float-browser',
                  creator_name: 'kore.browser',
                  flavor: 'browser',
                  label: 'Docs',
                  panel_config: { url: 'https://example.com/docs' },
                },
              ],
            },
          ],
        },
      ],
    }

    const res = reconcileSessionView(initial, view, SAMPLE_ROSTER, {
      applyFocus: false,
      viewport: { vw: 1000, vh: 800 },
    })

    assert.equal(res.changed, true)
    // Mounted terminal tab kept exact id ('t1') and groupId ('g1') -> zero unmount!
    assert.equal(res.state.tabs.t1.kind, 'terminal')
    assert.equal(res.state.tabs.t1.blockId, 'block:11111111-1111-1111-1111-111111111111')
    assert.deepEqual(res.state.groups.g1.tabIds, ['t1'])

    // Split tree matches horizontal(0.4) -> [g1, vertical(0.6) -> [browser, files]]
    assert.equal(res.state.root.type, 'split')
    assert.equal(res.state.root.dir, 'row')
    assert.equal(res.state.root.ratio, 0.4)
    assert.equal(res.state.root.a.type, 'group')
    assert.equal(res.state.root.a.groupId, 'g1')
    assert.equal(res.state.root.b.type, 'split')
    assert.equal(res.state.root.b.dir, 'col')
    assert.equal(res.state.root.b.ratio, 0.6)

    // Verify BrowserView & FilesView tabs
    const allTabs = Object.values(res.state.tabs)
    const browserTab = allTabs.find((t) => t.kind === 'browser')
    const filesTab = allTabs.find((t) => t.kind === 'files')
    assert.ok(browserTab && browserTab.kind === 'browser')
    assert.equal(browserTab.blockId, 'block:browser1')
    assert.equal(browserTab.url, 'http://localhost:8427/report/index.html')
    assert.equal(browserTab.title, 'Preview')

    assert.ok(filesTab && filesTab.kind === 'files')
    assert.equal(filesTab.blockId, 'block:files1')
    assert.equal(filesTab.node_ip, '10.0.0.1')
    assert.equal(filesTab.root, '/workspace')
    assert.equal(filesTab.path, '/workspace/src')
    assert.equal(filesTab.selectedFile, '/workspace/src/main.ts')

    // Verify Floating layer mapped to floatingPanes with converted pixel bounds
    assert.equal(res.state.floatingPanes.length, 1)
    const flt = res.state.floatingPanes[0]
    assert.equal(flt.v21LayerId, 'layer:float1')
    assert.equal(flt.tab.kind, 'browser')
    assert.equal(flt.tab.url, 'https://example.com/docs')
    assert.equal(flt.x, 200)
    assert.equal(flt.y, 120)
    assert.equal(flt.w, 500)
    assert.equal(flt.h, 480)
  })
})

describe('Non-focus-stealing invariant (computeShouldApplyFocus & applyFocus: false)', () => {
  it('computeShouldApplyFocus returns true ONLY when active_window_id or focused_block_id changed', () => {
    const view1: V21SessionView = {
      revision: 1,
      session_id: 'session:1',
      active_window_id: 'window:w1',
      windows: [{ window_id: 'window:w1', focused_block_id: 'block:a', layers: [] }],
    }
    // Bootstrap (no previous focus) -> false
    assert.equal(computeShouldApplyFocus(null, view1), false)
    assert.equal(computeShouldApplyFocus(undefined, view1), false)

    const snap1 = extractFocusSnapshot(view1)
    assert.deepEqual(snap1, {
      windowId: 'window:w1',
      blockId: 'block:a',
      zoomedBlockId: null,
      windowZoomedBlocks: { 'window:w1': null },
    })

    // Revision increments (e.g. background split), same active window & focused block -> false!
    const view2SameFocus: V21SessionView = {
      revision: 2,
      session_id: 'session:1',
      active_window_id: 'window:w1',
      windows: [{ window_id: 'window:w1', focused_block_id: 'block:a', layers: [] }],
    }
    assert.equal(computeShouldApplyFocus(snap1, view2SameFocus), false)

    // Focused block changed -> true!
    const view3BlockFocusChanged: V21SessionView = {
      revision: 3,
      session_id: 'session:1',
      active_window_id: 'window:w1',
      windows: [{ window_id: 'window:w1', focused_block_id: 'block:b', layers: [] }],
    }
    assert.equal(computeShouldApplyFocus(snap1, view3BlockFocusChanged), true)

    // Active window changed -> true!
    const view4WinChanged: V21SessionView = {
      revision: 4,
      session_id: 'session:1',
      active_window_id: 'window:w2',
      windows: [
        { window_id: 'window:w1', focused_block_id: 'block:a', layers: [] },
        { window_id: 'window:w2', focused_block_id: 'block:c', layers: [] },
      ],
    }
    assert.equal(computeShouldApplyFocus(snap1, view4WinChanged), true)
  })

  it('reconcileSessionView with applyFocus: false NEVER steals focusedGroupId, zoomedGroupId, activeWorkspaceId, or mainMode', () => {
    const initial = makeBaseState({ mainMode: 'overview' })
    // Seed a 2-pane zoomed state on ws1
    const baseView: V21SessionView = {
      revision: 10,
      session_id: 'session:1',
      active_window_id: 'window:w2', // server points to w2, but applyFocus is false!
      windows: [
        {
          window_id: 'window:w1',
          focused_block_id: 'block:browser2',
          layers: [
            {
              layer_id: 'layer:t1',
              kind: 'tiled',
              layout: {
                split: {
                  split_id: 'split:s1',
                  direction: 'horizontal',
                  ratio: 0.5,
                  before: { block_id: 'block:11111111-1111-1111-1111-111111111111' },
                  after: { block_id: 'block:browser2' },
                },
              },
              blocks: [
                { block_id: 'block:11111111-1111-1111-1111-111111111111', flavor: 'kore.terminal.shell' },
                { block_id: 'block:browser2', flavor: 'kore.browser.view', panel_config: { url: 'http://localhost:3000' } },
              ],
            },
          ],
        },
        {
          window_id: 'window:w2',
          focused_block_id: 'block:files2',
          layers: [
            {
              layer_id: 'layer:t2',
              kind: 'tiled',
              layout: { block_id: 'block:files2' },
              blocks: [{ block_id: 'block:files2', flavor: 'kore.file.browser', panel_config: { path: '/tmp' } }],
            },
          ],
        },
      ],
    }

    // Also set zoomedGroupId on initial state to verify it is preserved when applyFocus === false
    const zoomedInitial: PaneState = {
      ...initial,
      zoomedGroupId: 'g1',
      workspaces: {
        ...initial.workspaces,
        ws1: {
          ...initial.workspaces.ws1,
          layout: { ...initial.workspaces.ws1.layout, zoomedGroupId: 'g1' },
        },
      },
    }

    const resNoFocus = reconcileSessionView(zoomedInitial, baseView, SAMPLE_ROSTER, {
      applyFocus: false,
    })
    assert.equal(resNoFocus.state.activeWorkspaceId, 'ws1')
    assert.equal(resNoFocus.state.focusedGroupId, 'g1')
    assert.equal(resNoFocus.state.zoomedGroupId, 'g1')
    assert.equal(resNoFocus.state.mainMode, 'overview')
    assert.equal(resNoFocus.state.workspaceOrder.length, 2)

    // Now applyFocus: true -> switches to window:w2 and workbench mode!
    const resFocus = reconcileSessionView(resNoFocus.state, baseView, SAMPLE_ROSTER, {
      applyFocus: true,
    })
    assert.notEqual(resFocus.state.activeWorkspaceId, 'ws1')
    assert.equal(resFocus.state.workspaces[resFocus.state.activeWorkspaceId].v21WindowId, 'window:w2')
    assert.equal(resFocus.state.mainMode, 'workbench')
  })
})

describe('patchBlockConfig: zero-remount, zero-focus-change in-place updates', () => {
  it('patches browser.url and files.path/selectedFile without changing tab id or focus', () => {
    const initial = makeBaseState({ mainMode: 'overview' })
    const view: V21SessionView = {
      revision: 1,
      session_id: 'session:1',
      active_window_id: 'window:w1',
      windows: [
        {
          window_id: 'window:w1',
          focused_block_id: 'block:11111111-1111-1111-1111-111111111111',
          layers: [
            {
              layer_id: 'layer:t1',
              kind: 'tiled',
              layout: {
                split: {
                  split_id: 'split:1',
                  direction: 'horizontal',
                  ratio: 0.5,
                  before: { block_id: 'block:11111111-1111-1111-1111-111111111111' },
                  after: {
                    split: {
                      split_id: 'split:2',
                      direction: 'vertical',
                      ratio: 0.5,
                      before: { block_id: 'block:b1' },
                      after: { block_id: 'block:f1' },
                    },
                  },
                },
              },
              blocks: [
                { block_id: 'block:11111111-1111-1111-1111-111111111111', flavor: 'kore.terminal.shell' },
                { block_id: 'block:b1', flavor: 'kore.browser.view', panel_config: { url: 'http://localhost:3000' } },
                { block_id: 'block:f1', flavor: 'kore.file.browser', panel_config: { path: '/a', root: '/a' } },
              ],
            },
          ],
        },
      ],
    }

    const s1 = reconcileSessionView(initial, view, SAMPLE_ROSTER, { applyFocus: false }).state
    const origBrowser = Object.values(s1.tabs).find((t) => t.blockId === 'block:b1')!
    const origFiles = Object.values(s1.tabs).find((t) => t.blockId === 'block:f1')!

    const p1 = patchBlockConfig(s1, 'block:b1', { url: '8427/new-page', title: 'Updated' })
    assert.equal(p1.changed, true)
    const nextBrowser = p1.state.tabs[origBrowser.id]
    assert.equal(nextBrowser.id, origBrowser.id) // ZERO remount!
    assert.equal(nextBrowser.kind, 'browser')
    if (nextBrowser.kind === 'browser') {
      assert.equal(nextBrowser.url, 'http://localhost:8427/new-page')
      assert.equal(nextBrowser.title, 'Updated')
    }
    assert.equal(p1.state.focusedGroupId, s1.focusedGroupId)
    assert.equal(p1.state.activeWorkspaceId, s1.activeWorkspaceId)
    assert.equal(p1.state.mainMode, 'overview')

    const p2 = patchBlockConfig(p1.state, 'block:f1', {
      path: '/a/sub',
      selected_file: '/a/sub/index.ts',
    })
    assert.equal(p2.changed, true)
    const nextFiles = p2.state.tabs[origFiles.id]
    assert.equal(nextFiles.id, origFiles.id) // ZERO remount!
    assert.equal(nextFiles.kind, 'files')
    if (nextFiles.kind === 'files') {
      assert.equal(nextFiles.path, '/a/sub')
      assert.equal(nextFiles.root, '/a/sub')
      assert.equal(nextFiles.selectedFile, '/a/sub/index.ts')
    }
    assert.equal(p2.state.focusedGroupId, s1.focusedGroupId)
    assert.equal(p2.state.mainMode, 'overview')
  })
})

describe('v2.1 WS client_perform_requested / client_prompt_requested / client.reply bridge', () => {
  it('parses client_perform_requested and builds strict v2.1 client.reply frames', () => {
    const ev = parseV21EventFrame({
      t: 'event',
      seq: 11,
      payload: {
        type: 'client_perform_requested',
        payload: {
          call_id: 'call:abc',
          action: 'app.open',
          args: { url: 'http://10.0.0.1:8427/report', split: 'down' },
          requested_by: 'client:cli1',
          timeout_ms: 10000,
        },
      },
    })
    assert.ok(ev && ev.kind === 'client_perform_requested')
    assert.equal(ev.data.call_id, 'call:abc')
    assert.equal(ev.data.action, 'app.open')

    const parsed = parseAppOpenArgs(ev.data.args, '10.0.0.1')
    assert.deepEqual(parsed, {
      kind: 'browser',
      url: 'http://10.0.0.1:8427/report',
      split: 'down',
      focus: false,
    })

    const okReply = buildClientReplyFrame('reply_1', 'call:abc', {
      ok: true,
      result: { ok: true, opened: 'http://10.0.0.1:8427/report' },
    })
    assert.deepEqual(okReply, {
      t: 'request',
      id: 'reply_1',
      method: 'client.reply',
      payload: {
        call_id: 'call:abc',
        result: { ok: true, opened: 'http://10.0.0.1:8427/report' },
      },
    })
    assert.equal('error' in okReply.payload, false)

    const errReply = buildClientReplyFrame('reply_2', 'call:abc', {
      ok: false,
      code: 'bad_request',
      message: 'missing url',
    })
    assert.deepEqual(errReply, {
      t: 'request',
      id: 'reply_2',
      method: 'client.reply',
      payload: {
        call_id: 'call:abc',
        error: { code: 'bad_request', message: 'missing url' },
      },
    })
    assert.equal('result' in errReply.payload, false)
  })

  it('routes app.open for external URLs, file:// URIs, and directories with non-focus-stealing defaults', () => {
    assert.deepEqual(
      parseAppOpenArgs({ url: 'https://example.com', external: true }, '10.0.0.1'),
      { kind: 'external', url: 'https://example.com/' },
    )
    assert.deepEqual(
      parseAppOpenArgs({ url: 'file:///workspace/src/app.tsx' }, '10.0.0.1'),
      {
        kind: 'files',
        node_ip: '10.0.0.1',
        root: '/workspace/src',
        path: '/workspace/src',
        selectedFile: '/workspace/src/app.tsx',
        split: 'right',
        focus: false,
      },
    )
    assert.deepEqual(
      parseAppOpenArgs({ path: '/workspace/docs', split: 'up', focus: true }, '10.0.0.1'),
      {
        kind: 'files',
        node_ip: '10.0.0.1',
        root: '/workspace/docs',
        path: '/workspace/docs',
        split: 'up',
        focus: true,
      },
    )
  })

  it('parses client_prompt_requested (nested prompt & flat shape) and builds accept/reject client.reply', () => {
    const nested = parseV21EventFrame({
      t: 'event',
      seq: 20,
      payload: {
        type: 'client_prompt_requested',
        payload: {
          call_id: 'call:prompt1',
          prompt: {
            title: 'Confirm Session Destroy',
            message: 'This will terminate 2 active agents.',
            session_id: 'session:default',
            blocks: ['block:a', 'block:b'],
            agents: ['claude', 'codex'],
            details: { force: false },
            options: [
              { value: 'soft', label: 'Soft close (60s undo)' },
              { value: 'force', label: 'Force terminate' },
            ],
            timeout_ms: 30000,
          },
        },
      },
    })
    assert.ok(nested && nested.kind === 'client_prompt_requested')
    assert.equal(nested.data.call_id, 'call:prompt1')
    assert.equal(nested.data.title, 'Confirm Session Destroy')
    assert.equal(nested.data.session_id, 'session:default')
    assert.deepEqual(nested.data.blocks, ['block:a', 'block:b'])
    assert.deepEqual(nested.data.agents, ['claude', 'codex'])
    assert.equal(nested.data.options?.length, 2)
    assert.equal(nested.data.timeout_ms, 30000)

    const acceptReply = buildClientReplyFrame('reply_3', nested.data.call_id, {
      ok: true,
      result: { accepted: true, choice: 'soft' },
    })
    assert.deepEqual(acceptReply.payload, {
      call_id: 'call:prompt1',
      result: { accepted: true, choice: 'soft' },
    })

    const rejectReply = buildClientReplyFrame('reply_4', nested.data.call_id, {
      ok: true,
      result: { accepted: false },
    })
    assert.deepEqual(rejectReply.payload, {
      call_id: 'call:prompt1',
      result: { accepted: false },
    })

    const ended = parseV21EventFrame({
      t: 'event',
      seq: 21,
      payload: {
        type: 'client_prompt_ended',
        payload: { call_id: 'call:prompt1', reason: 'timeout' },
      },
    })
    assert.deepEqual(ended, {
      kind: 'client_prompt_ended',
      data: { call_id: 'call:prompt1', reason: 'timeout' },
    })
  })

  it('builds strict v2.1 ControlHello advertising app.open and ui.prompt inside allowed features field', () => {
    const hello = buildControlHelloFrame({
      instanceId: 'web_test1',
      features: ['app.open', 'ui.prompt'],
    })
    assert.deepEqual(Object.keys(hello).sort(), [
      'api_min_revision',
      'api_revision',
      'client',
      'features',
      't',
    ])
    assert.deepEqual(hello.features, ['app.open', 'ui.prompt'])

    // Verify block_config_changed does not trigger redundant roster refresh
    const cfgEv = classifyControlEvent({
      t: 'event',
      seq: 99,
      payload: {
        type: 'session_event',
        payload: {
          session_id: 'session:1',
          event: { type: 'block_config_changed', payload: { block_id: 'block:b1', panel_config: { url: 'http://x' } } },
        },
      },
    })
    assert.equal(cfgEv.shouldRefreshRoster, false)
  })
})

describe('Round-1 hardening fixes (Stream 3 Web Workbench)', () => {
  it('Fix 1: CLI-created terminal split reconciles blockId -> live roster session name without unmounting', () => {
    const initial = makeBaseState()
    // First view arrives BEFORE roster has the newly split terminal block
    const viewWithCliSplit: V21SessionView = {
      revision: 2,
      session_id: 'session:s1',
      active_window_id: 'window:w1',
      windows: [
        {
          window_id: 'window:w1',
          focused_block_id: 'block:11111111-1111-1111-1111-111111111111',
          layers: [
            {
              layer_id: 'layer:t1',
              kind: 'tiled',
              layout: {
                split: {
                  split_id: 'split:cli1',
                  direction: 'horizontal',
                  ratio: 0.5,
                  before: { block_id: 'block:11111111-1111-1111-1111-111111111111' },
                  after: { block_id: 'block:22222222-2222-2222-2222-222222222222' },
                },
              },
              blocks: [
                { block_id: 'block:11111111-1111-1111-1111-111111111111', flavor: 'kore.terminal.shell' },
                { block_id: 'block:22222222-2222-2222-2222-222222222222', flavor: 'kore.terminal.shell' },
              ],
            },
          ],
        },
      ],
    }

    const r1 = reconcileSessionView(initial, viewWithCliSplit, SAMPLE_ROSTER, { applyFocus: false })
    const splitTab1 = Object.values(r1.state.tabs).find(
      (t) => t.blockId === 'block:22222222-2222-2222-2222-222222222222',
    )
    assert.ok(splitTab1 && splitTab1.kind === 'terminal')
    assert.equal(splitTab1.name, 'block:22222222-2222-2222-2222-222222222222')

    // Subsequent roster includes the real PTY name keyed by entity_id === blockId
    const updatedRoster: Roster = {
      ...SAMPLE_ROSTER,
      sessions: [
        ...SAMPLE_ROSTER.sessions,
        {
          name: 'kore-t-cli999',
          node_ip: '10.0.0.1',
          state: 'idle',
          writable: true,
          cwd: '/workspace',
          entity_id: 'block:22222222-2222-2222-2222-222222222222',
          provider: 'shell',
          runtime: 'native-pty',
        },
      ],
    }

    const r2 = reconcileSessionView(
      r1.state,
      { ...viewWithCliSplit, revision: 3 },
      updatedRoster,
      { applyFocus: false },
    )
    const splitTab2 = r2.state.tabs[splitTab1.id]
    assert.ok(splitTab2 && splitTab2.kind === 'terminal')
    assert.equal(splitTab2.id, splitTab1.id) // zero unmount
    assert.equal(splitTab2.blockId, 'block:22222222-2222-2222-2222-222222222222')
    assert.equal(splitTab2.name, 'kore-t-cli999')
    assert.equal(r2.state.workspaceOrder.length, 1)
  })

  it('Fix 2: reconcileSessionView preserves local client-only browser & files tabs opened via app.open', () => {
    const base = makeBaseState()
    const withLocalPanels: PaneState = {
      ...base,
      root: {
        type: 'split',
        id: 's_local',
        dir: 'row',
        ratio: 0.5,
        a: { type: 'group', groupId: 'g1' },
        b: {
          type: 'split',
          id: 's_local2',
          dir: 'col',
          ratio: 0.5,
          a: { type: 'group', groupId: 'g_local_browser' },
          b: { type: 'group', groupId: 'g_local_files' },
        },
      },
      groups: {
        ...base.groups,
        g_local_browser: { id: 'g_local_browser', tabIds: ['t_local_b'], activeTabId: 't_local_b' },
        g_local_files: { id: 'g_local_files', tabIds: ['t_local_f'], activeTabId: 't_local_f' },
      },
      tabs: {
        ...base.tabs,
        t_local_b: { id: 't_local_b', kind: 'browser', url: 'http://localhost:8427/report' },
        t_local_f: {
          id: 't_local_f',
          kind: 'files',
          node_ip: '10.0.0.1',
          root: '/workspace/docs',
          path: '/workspace/docs',
        },
      },
      focusedGroupId: 'g_local_browser',
    }
    withLocalPanels.workspaces.ws1 = {
      ...withLocalPanels.workspaces.ws1,
      layout: {
        root: withLocalPanels.root,
        groups: withLocalPanels.groups,
        tabs: withLocalPanels.tabs,
        focusedGroupId: withLocalPanels.focusedGroupId,
        zoomedGroupId: null,
      },
    }

    const view: V21SessionView = {
      revision: 12,
      session_id: 'session:s1',
      active_window_id: 'window:w1',
      windows: [
        {
          window_id: 'window:w1',
          focused_block_id: 'block:11111111-1111-1111-1111-111111111111',
          layers: [
            {
              layer_id: 'layer:t1',
              kind: 'tiled',
              layout: { block_id: 'block:11111111-1111-1111-1111-111111111111' },
              blocks: [{ block_id: 'block:11111111-1111-1111-1111-111111111111', flavor: 'kore.terminal.shell' }],
            },
          ],
        },
      ],
    }

    const res = reconcileSessionView(withLocalPanels, view, SAMPLE_ROSTER, { applyFocus: false })
    assert.equal(res.changed, true)
    // Local client-only browser & files tabs survive with exact tab IDs and group IDs (zero unmount!)
    assert.ok(res.state.tabs.t_local_b && res.state.tabs.t_local_b.kind === 'browser')
    assert.equal(res.state.tabs.t_local_b.url, 'http://localhost:8427/report')
    assert.ok(res.state.tabs.t_local_f && res.state.tabs.t_local_f.kind === 'files')
    assert.equal(res.state.tabs.t_local_f.path, '/workspace/docs')
    assert.ok(res.state.groups.g_local_browser)
    assert.ok(res.state.groups.g_local_files)
    // Focus on local browser panel is not stolen when applyFocus === false
    assert.equal(res.state.focusedGroupId, 'g_local_browser')
  })

  it('Fix 3: closing last window (windows: []) and session_destroyed purge ghost workspaces & floating panes', () => {
    const initial = makeBaseState()
    const view1: V21SessionView = {
      revision: 1,
      session_id: 'session:alpha',
      active_window_id: 'window:w1',
      windows: [
        {
          window_id: 'window:w1',
          layers: [
            {
              layer_id: 'layer:t1',
              kind: 'tiled',
              layout: { block_id: 'block:b_only' },
              blocks: [{ block_id: 'block:b_only', flavor: 'kore.browser.view', panel_config: { url: 'http://localhost:3000' } }],
            },
            {
              layer_id: 'layer:flt1',
              kind: 'floating',
              bounds: [0.1, 0.1, 0.4, 0.4],
              blocks: [{ block_id: 'block:f_flt', flavor: 'kore.file.browser', panel_config: { path: '/tmp' } }],
            },
          ],
        },
      ],
    }
    const s1 = reconcileSessionView(initial, view1, SAMPLE_ROSTER, { applyFocus: true }).state
    assert.equal(s1.floatingPanes.length, 1)
    assert.equal(s1.workspaces[s1.activeWorkspaceId].v21SessionId, 'session:alpha')

    // Also add a second session workspace + floating pane to ensure isolation
    const view2: V21SessionView = {
      revision: 1,
      session_id: 'session:beta',
      active_window_id: 'window:w_beta',
      windows: [
        {
          window_id: 'window:w_beta',
          layers: [
            {
              layer_id: 'layer:t_beta',
              kind: 'tiled',
              layout: { block_id: 'block:beta_b' },
              blocks: [{ block_id: 'block:beta_b', flavor: 'kore.browser.view', panel_config: { url: 'http://localhost:4000' } }],
            },
            {
              layer_id: 'layer:flt_beta',
              kind: 'floating',
              bounds: [0.2, 0.2, 0.4, 0.4],
              blocks: [{ block_id: 'block:beta_flt', flavor: 'kore.browser.view', panel_config: { url: 'http://localhost:4001' } }],
            },
          ],
        },
      ],
    }
    const s2 = reconcileSessionView(s1, view2, SAMPLE_ROSTER, { applyFocus: false }).state
    assert.equal(s2.workspaceOrder.length, 2)
    assert.equal(s2.floatingPanes.length, 2)

    // Close last window of session:alpha (`windows: []`) -> purges alpha workspace & float, keeps beta!
    const afterEmptyWin = reconcileSessionView(
      s2,
      { revision: 2, session_id: 'session:alpha', windows: [] },
      SAMPLE_ROSTER,
      { applyFocus: false },
    )
    assert.equal(afterEmptyWin.changed, true)
    assert.equal(afterEmptyWin.state.workspaceOrder.length, 1)
    assert.equal(
      afterEmptyWin.state.workspaces[afterEmptyWin.state.activeWorkspaceId].v21SessionId,
      'session:beta',
    )
    assert.equal(afterEmptyWin.state.floatingPanes.length, 1)
    assert.equal(afterEmptyWin.state.floatingPanes[0].v21SessionId, 'session:beta')

    // Destroy last remaining session (`session:beta`) -> purges beta and seeds one clean empty workspace
    const afterDestroyBeta = removeSessionFromPaneState(afterEmptyWin.state, 'session:beta')
    assert.equal(afterDestroyBeta.changed, true)
    assert.equal(afterDestroyBeta.state.workspaceOrder.length, 1)
    assert.equal(Object.keys(afterDestroyBeta.state.tabs).length, 0)
    assert.equal(afterDestroyBeta.state.floatingPanes.length, 0)
    assert.equal(afterDestroyBeta.state.workspaces[afterDestroyBeta.state.activeWorkspaceId].v21SessionId, undefined)

    // parseV21EventFrame handles both top-level and nested session_destroyed
    assert.deepEqual(
      parseV21EventFrame({
        t: 'event',
        seq: 50,
        payload: { type: 'session_destroyed', payload: { session_id: 'session:alpha' } },
      }),
      { kind: 'session_destroyed', session_id: 'session:alpha' },
    )
    assert.deepEqual(
      parseV21EventFrame({
        t: 'event',
        seq: 51,
        payload: {
          type: 'session_event',
          payload: { session_id: 'session:beta', event: { type: 'session_destroyed', payload: {} } },
        },
      }),
      { kind: 'session_destroyed', session_id: 'session:beta' },
    )
  })

  it('Fix 5: V21BootstrapPayload supports attach_all.sessions for multi-session hydration', () => {
    const payload: V21BootstrapPayload = {
      client_id: 'c1',
      selected_session: null,
      attached_sessions: [],
      attach_all: { sessions: [{ session_id: 'session:1' }, { session_id: 'session:2' }] },
    }
    assert.equal(payload.attach_all?.sessions?.length, 2)
  })

  it('Fix 6: normalizeClientPromptRequest preserves kind, options, details (stringified), blocks, agents, and receipt-time deadlineAt', () => {
    const now = 1_700_000_000_000
    const normalized = normalizeClientPromptRequest(
      'call:ui1',
      {
        title: 'Destroy Session',
        message: 'Confirm permanent deletion',
        confirm_token: 'tok_123',
        details: { force: true, count: 3 },
        options: [
          { value: 'yes', label: 'Delete' },
          { value: 'no', label: 'Keep' },
        ],
        affected_blocks: ['block:1', 'block:2'],
        active_agents: ['claude'],
      },
      { sessionId: 'session:main', timeoutMs: 15_000, now },
    )

    assert.equal(normalized.call_id, 'call:ui1')
    assert.equal(normalized.kind, 'destructive')
    assert.equal(normalized.session_id, 'session:main')
    assert.deepEqual(normalized.blocks, ['block:1', 'block:2'])
    assert.deepEqual(normalized.agents, ['claude'])
    assert.equal(normalized.options?.length, 2)
    assert.equal(typeof normalized.details, 'string')
    assert.ok((normalized.details as string).includes('"force": true'))
    assert.equal(normalized.timeout_ms, 15_000)
    assert.equal(normalized.deadlineAt, now + 15_000)

    // Default 28_000ms fallback when timeout_ms is absent
    const defaultTtl = normalizeClientPromptRequest('call:ui2', { title: 'Confirm', action: 'session.kill' }, { now })
    assert.equal(defaultTtl.kind, 'destructive')
    assert.equal(defaultTtl.deadlineAt, now + 28_000)
  })

  it('Fix 7: parseAppOpenArgs prioritizes explicit is_dir/is_file/path/selected_file over dot-filename heuristic', () => {
    // Directory containing dots with `is_dir: true`
    assert.deepEqual(
      parseAppOpenArgs({ url: 'file:///workspace/kore-v0.8.2', is_dir: true }, '10.0.0.1'),
      {
        kind: 'files',
        node_ip: '10.0.0.1',
        root: '/workspace/kore-v0.8.2',
        path: '/workspace/kore-v0.8.2',
        split: 'right',
        focus: false,
      },
    )
    // Directory containing dots with bare path + `is_dir: true`
    assert.deepEqual(
      parseAppOpenArgs({ url: '/workspace/kore-v0.8.2', is_dir: true }, '10.0.0.1'),
      {
        kind: 'files',
        node_ip: '10.0.0.1',
        root: '/workspace/kore-v0.8.2',
        path: '/workspace/kore-v0.8.2',
        split: 'right',
        focus: false,
      },
    )
    // Directory containing dots passed as explicit `path` alongside `file://` URL (no `selected_file`)
    assert.deepEqual(
      parseAppOpenArgs({ url: 'file:///workspace/kore-v0.8.2', path: '/workspace/kore-v0.8.2' }, '10.0.0.1'),
      {
        kind: 'files',
        node_ip: '10.0.0.1',
        root: '/workspace/kore-v0.8.2',
        path: '/workspace/kore-v0.8.2',
        split: 'right',
        focus: false,
      },
    )
    // Explicit `is_file: true` forces file selection even without extension
    assert.deepEqual(
      parseAppOpenArgs({ url: '/workspace/Makefile', is_file: true }, '10.0.0.1'),
      {
        kind: 'files',
        node_ip: '10.0.0.1',
        root: '/workspace',
        path: '/workspace',
        selectedFile: '/workspace/Makefile',
        split: 'right',
        focus: false,
      },
    )
  })

  it('Fix 9: kore zoom on already-focused block updates zoomedGroupId even with applyFocus: false, and config clear/replace drops stale url & selectedFile', () => {
    const initial = makeBaseState()
    const viewUnzoomed: V21SessionView = {
      revision: 1,
      session_id: 'session:z1',
      active_window_id: 'window:w1',
      windows: [
        {
          window_id: 'window:w1',
          focused_block_id: 'block:11111111-1111-1111-1111-111111111111',
          zoomed_block_id: null,
          layers: [
            {
              layer_id: 'layer:t1',
              kind: 'tiled',
              layout: {
                split: {
                  split_id: 's1',
                  direction: 'horizontal',
                  ratio: 0.5,
                  before: { block_id: 'block:11111111-1111-1111-1111-111111111111' },
                  after: {
                    split: {
                      split_id: 's2',
                      direction: 'vertical',
                      ratio: 0.5,
                      before: { block_id: 'block:b1' },
                      after: { block_id: 'block:f1' },
                    },
                  },
                },
              },
              blocks: [
                { block_id: 'block:11111111-1111-1111-1111-111111111111', flavor: 'kore.terminal.shell' },
                { block_id: 'block:b1', flavor: 'kore.browser.view', panel_config: { url: 'http://localhost:8000' } },
                {
                  block_id: 'block:f1',
                  flavor: 'kore.file.browser',
                  panel_config: { path: '/repo/src', root: '/repo/src', selected_file: '/repo/src/a.ts' },
                },
              ],
            },
          ],
        },
      ],
    }

    const s1 = reconcileSessionView(initial, viewUnzoomed, SAMPLE_ROSTER, { applyFocus: false }).state
    const snap1 = extractFocusSnapshot(viewUnzoomed)
    assert.equal(s1.zoomedGroupId, null)

    // Server zooms the ALREADY-FOCUSED block: computeShouldApplyFocus is false, yet zoomedGroupId MUST update!
    const viewZoomed: V21SessionView = {
      ...viewUnzoomed,
      revision: 2,
      windows: [
        {
          ...viewUnzoomed.windows![0],
          zoomed_block_id: 'block:11111111-1111-1111-1111-111111111111',
        },
      ],
    }
    assert.equal(computeShouldApplyFocus(snap1, viewZoomed), false)
    const s2 = reconcileSessionView(s1, viewZoomed, SAMPLE_ROSTER, {
      applyFocus: false,
      prevFocus: snap1,
    }).state
    assert.equal(s2.zoomedGroupId, 'g1')

    // Server unzooms the block -> zoomedGroupId clears back to null
    const snap2 = extractFocusSnapshot(viewZoomed)
    const viewReUnzoomed: V21SessionView = {
      ...viewUnzoomed,
      revision: 3,
      windows: [{ ...viewUnzoomed.windows![0], zoomed_block_id: null }],
    }
    const s3 = reconcileSessionView(s2, viewReUnzoomed, SAMPLE_ROSTER, {
      applyFocus: false,
      prevFocus: snap2,
    }).state
    assert.equal(s3.zoomedGroupId, null)

    // `block set-config --clear` via patchBlockConfig (both `{}` and `null`) clears browser url
    const clearedBrowser = patchBlockConfig(s3, 'block:b1', {})
    assert.equal(clearedBrowser.changed, true)
    const bTabAfterClear = Object.values(clearedBrowser.state.tabs).find((t) => t.blockId === 'block:b1')
    assert.ok(bTabAfterClear && bTabAfterClear.kind === 'browser')
    assert.equal(bTabAfterClear.url, '')

    // `block set-config --path /new/dir` via patchBlockConfig drops stale `selectedFile`
    const replacedFiles = patchBlockConfig(clearedBrowser.state, 'block:f1', { path: '/new/dir' })
    assert.equal(replacedFiles.changed, true)
    const fTabAfterReplace = Object.values(replacedFiles.state.tabs).find((t) => t.blockId === 'block:f1')
    assert.ok(fTabAfterReplace && fTabAfterReplace.kind === 'files')
    assert.equal(fTabAfterReplace.path, '/new/dir')
    assert.equal(fTabAfterReplace.root, '/new/dir')
    assert.equal(fTabAfterReplace.selectedFile, undefined)

    // `reconcileSessionView` with `panel_config: null` or `{ path: '/other' }` also clears stale url & selectedFile
    const viewCleared: V21SessionView = {
      ...viewUnzoomed,
      revision: 4,
      windows: [
        {
          ...viewUnzoomed.windows![0],
          layers: [
            {
              ...viewUnzoomed.windows![0].layers![0],
              blocks: [
                { block_id: 'block:11111111-1111-1111-1111-111111111111', flavor: 'kore.terminal.shell' },
                { block_id: 'block:b1', flavor: 'kore.browser.view', panel_config: null },
                { block_id: 'block:f1', flavor: 'kore.file.browser', panel_config: { path: '/other' } },
              ],
            },
          ],
        },
      ],
    }
    const s4 = reconcileSessionView(s1, viewCleared, SAMPLE_ROSTER, { applyFocus: false }).state
    const bTab4 = Object.values(s4.tabs).find((t) => t.blockId === 'block:b1')
    const fTab4 = Object.values(s4.tabs).find((t) => t.blockId === 'block:f1')
    assert.ok(bTab4 && bTab4.kind === 'browser' && bTab4.url === '')
    assert.ok(fTab4 && fTab4.kind === 'files' && fTab4.path === '/other' && fTab4.selectedFile === undefined)
  })

  it('Fix 10: multi-block floating layers assign distinct flt IDs and preserve per-block identity across reconciles', () => {
    const initial = makeBaseState()
    const viewMultiFloat: V21SessionView = {
      revision: 1,
      session_id: 'session:flt',
      active_window_id: 'window:w1',
      windows: [
        {
          window_id: 'window:w1',
          layers: [
            {
              layer_id: 'layer:tiled',
              kind: 'tiled',
              layout: { block_id: 'block:11111111-1111-1111-1111-111111111111' },
              blocks: [{ block_id: 'block:11111111-1111-1111-1111-111111111111', flavor: 'kore.terminal.shell' }],
            },
            {
              layer_id: 'layer:multi_float',
              kind: 'floating',
              bounds: [0.1, 0.1, 0.5, 0.5],
              blocks: [
                { block_id: 'block:flt_a', flavor: 'kore.browser.view', panel_config: { url: 'http://localhost:3001' } },
                { block_id: 'block:flt_b', flavor: 'kore.browser.view', panel_config: { url: 'http://localhost:3002' } },
              ],
            },
          ],
        },
      ],
    }

    const r1 = reconcileSessionView(initial, viewMultiFloat, SAMPLE_ROSTER, { applyFocus: false })
    assert.equal(r1.state.floatingPanes.length, 2)
    const [fltA1, fltB1] = r1.state.floatingPanes
    assert.notEqual(fltA1.id, fltB1.id)
    assert.equal(fltA1.tab.blockId, 'block:flt_a')
    assert.equal(fltB1.tab.blockId, 'block:flt_b')

    // Re-reconcile same multi-block floating layer -> IDs remain distinct AND stable per blockId!
    const r2 = reconcileSessionView(
      r1.state,
      { ...viewMultiFloat, revision: 2 },
      SAMPLE_ROSTER,
      { applyFocus: false },
    )
    assert.equal(r2.state.floatingPanes.length, 2)
    const [fltA2, fltB2] = r2.state.floatingPanes
    assert.notEqual(fltA2.id, fltB2.id)
    assert.equal(fltA2.id, fltA1.id)
    assert.equal(fltB2.id, fltB1.id)
  })
})

describe('Round-2 hardening fixes (H1, H2, M2, M3, M5)', () => {
  it('H1: prunes ghost duplicate non-v21 workspaces covered by reconciled tiled & floating panes while preserving uncovered/empty/other-session workspaces', () => {
    const base = makeBaseState()
    const splitTab = {
      id: 't2',
      kind: 'terminal' as const,
      blockId: 'block:22222222-2222-2222-2222-222222222222',
      node_ip: '10.0.0.1',
      name: 'kore-split',
      label: 'split',
      writable: true,
      runtime: 'native-pty',
      cwd: '/workspace',
    }
    const floatSourceTab = {
      id: 't3',
      kind: 'terminal' as const,
      blockId: 'block:33333333-3333-3333-3333-333333333333',
      node_ip: '10.0.0.1',
      name: 'kore-float',
      label: 'float',
      writable: true,
      runtime: 'native-pty',
      cwd: '/workspace',
    }
    const localUncoveredTab = {
      id: 't_local_uncovered',
      kind: 'browser' as const,
      url: 'http://localhost:9000',
    }
    const otherSessionTab = {
      id: 't_other_sess',
      kind: 'browser' as const,
      blockId: 'block:other-sess',
      url: 'http://localhost:9001',
    }

    const stateWithRaces: PaneState = {
      ...base,
      workspaces: {
        ...base.workspaces,
        // Ghost duplicate created by roster sync before `kore split` SessionView arrived
        ws_ghost_tiled: {
          id: 'ws_ghost_tiled',
          node_ip: '10.0.0.1',
          cwd: '/workspace',
          layout: {
            root: { type: 'group', groupId: 'g_ghost_tiled' },
            groups: { g_ghost_tiled: { id: 'g_ghost_tiled', tabIds: ['t2'], activeTabId: 't2' } },
            tabs: { t2: splitTab },
            focusedGroupId: 'g_ghost_tiled',
            zoomedGroupId: null,
          },
          createdAt: 1001,
          updatedAt: 1001,
        },
        // Ghost duplicate whose sole tab is promoted into a floating layer
        ws_ghost_float: {
          id: 'ws_ghost_float',
          node_ip: '10.0.0.1',
          cwd: '/workspace',
          layout: {
            root: { type: 'group', groupId: 'g_ghost_float' },
            groups: { g_ghost_float: { id: 'g_ghost_float', tabIds: ['t3'], activeTabId: 't3' } },
            tabs: { t3: floatSourceTab },
            focusedGroupId: 'g_ghost_float',
            zoomedGroupId: null,
          },
          createdAt: 1002,
          updatedAt: 1002,
        },
        // Unclaimed non-v21 workspace with an uncovered tab -> MUST survive
        ws_partial_local: {
          id: 'ws_partial_local',
          node_ip: '10.0.0.1',
          cwd: '/workspace',
          layout: {
            root: {
              type: 'split',
              id: 's_partial',
              dir: 'row',
              ratio: 0.5,
              a: { type: 'group', groupId: 'g_partial_a' },
              b: { type: 'group', groupId: 'g_partial_b' },
            },
            groups: {
              g_partial_a: { id: 'g_partial_a', tabIds: ['t2'], activeTabId: 't2' },
              g_partial_b: { id: 'g_partial_b', tabIds: ['t_local_uncovered'], activeTabId: 't_local_uncovered' },
            },
            tabs: { t2: splitTab, t_local_uncovered: localUncoveredTab },
            focusedGroupId: 'g_partial_a',
            zoomedGroupId: null,
          },
          createdAt: 1003,
          updatedAt: 1003,
        },
        // Empty non-v21 placeholder workspace -> MUST survive
        ws_empty_placeholder: {
          id: 'ws_empty_placeholder',
          node_ip: '10.0.0.1',
          cwd: '~',
          layout: {
            root: { type: 'group', groupId: 'g_empty' },
            groups: { g_empty: { id: 'g_empty', tabIds: [], activeTabId: null } },
            tabs: {},
            focusedGroupId: 'g_empty',
            zoomedGroupId: null,
          },
          createdAt: 1004,
          updatedAt: 1004,
        },
        // Another v2.1 session's workspace -> MUST survive
        ws_other_session: {
          id: 'ws_other_session',
          v21SessionId: 'session:other',
          v21WindowId: 'window:other',
          node_ip: '10.0.0.1',
          cwd: '~',
          layout: {
            root: { type: 'group', groupId: 'g_other' },
            groups: { g_other: { id: 'g_other', tabIds: ['t_other_sess'], activeTabId: 't_other_sess' } },
            tabs: { t_other_sess: otherSessionTab },
            focusedGroupId: 'g_other',
            zoomedGroupId: null,
          },
          createdAt: 1005,
          updatedAt: 1005,
        },
      },
      workspaceOrder: [
        'ws1',
        'ws_ghost_tiled',
        'ws_ghost_float',
        'ws_partial_local',
        'ws_empty_placeholder',
        'ws_other_session',
      ],
    }

    const rosterWithSplit: Roster = {
      ...SAMPLE_ROSTER,
      sessions: [
        ...SAMPLE_ROSTER.sessions,
        {
          name: 'kore-split',
          node_ip: '10.0.0.1',
          state: 'idle',
          writable: true,
          cwd: '/workspace',
          entity_id: 'block:22222222-2222-2222-2222-222222222222',
          provider: 'shell',
          runtime: 'native-pty',
        },
        {
          name: 'kore-float',
          node_ip: '10.0.0.1',
          state: 'idle',
          writable: true,
          cwd: '/workspace',
          entity_id: 'block:33333333-3333-3333-3333-333333333333',
          provider: 'shell',
          runtime: 'native-pty',
        },
      ],
    }

    const view: V21SessionView = {
      revision: 2,
      session_id: 'session:main',
      active_window_id: 'window:w1',
      windows: [
        {
          window_id: 'window:w1',
          focused_block_id: 'block:11111111-1111-1111-1111-111111111111',
          layers: [
            {
              layer_id: 'layer:tiled',
              kind: 'tiled',
              layout: {
                split: {
                  split_id: 's1',
                  direction: 'horizontal',
                  ratio: 0.5,
                  before: { block_id: 'block:11111111-1111-1111-1111-111111111111' },
                  after: { block_id: 'block:22222222-2222-2222-2222-222222222222' },
                },
              },
              blocks: [
                { block_id: 'block:11111111-1111-1111-1111-111111111111', flavor: 'kore.terminal.shell' },
                { block_id: 'block:22222222-2222-2222-2222-222222222222', flavor: 'kore.terminal.shell' },
              ],
            },
            {
              layer_id: 'layer:flt',
              kind: 'floating',
              bounds: [0.1, 0.1, 0.4, 0.4],
              blocks: [
                { block_id: 'block:33333333-3333-3333-3333-333333333333', flavor: 'kore.terminal.shell' },
              ],
            },
          ],
        },
      ],
    }

    const res = reconcileSessionView(stateWithRaces, view, rosterWithSplit, { applyFocus: false })
    assert.equal(res.changed, true)
    assert.equal(res.state.workspaces.ws_ghost_tiled, undefined)
    assert.equal(res.state.workspaces.ws_ghost_float, undefined)
    assert.deepEqual(res.state.workspaceOrder, [
      'ws1',
      'ws_partial_local',
      'ws_empty_placeholder',
      'ws_other_session',
    ])
    // Reused tab IDs in claimed tiled workspace & floating pane -> zero unmount
    assert.ok(res.state.tabs.t1)
    assert.ok(res.state.tabs.t2)
    assert.equal(res.state.floatingPanes.length, 1)
    assert.equal(res.state.floatingPanes[0].tab.id, 't3')
  })

  it('H2: collectStaleSessionIds detects offline-destroyed sessions across workspaces, floatingPanes, and tracked revisions', () => {
    const base = makeBaseState()
    const s1 = reconcileSessionView(
      base,
      {
        revision: 1,
        session_id: 'session:alive',
        active_window_id: 'window:w_alive',
        windows: [
          {
            window_id: 'window:w_alive',
            layers: [
              {
                layer_id: 'layer:t1',
                kind: 'tiled',
                layout: { block_id: 'block:11111111-1111-1111-1111-111111111111' },
                blocks: [{ block_id: 'block:11111111-1111-1111-1111-111111111111', flavor: 'kore.terminal.shell' }],
              },
            ],
          },
        ],
      },
      SAMPLE_ROSTER,
      { applyFocus: false },
    ).state

    const s2 = reconcileSessionView(
      s1,
      {
        revision: 1,
        session_id: 'session:dead_offline',
        active_window_id: 'window:w_dead',
        windows: [
          {
            window_id: 'window:w_dead',
            layers: [
              {
                layer_id: 'layer:t_dead',
                kind: 'tiled',
                layout: { block_id: 'block:dead_b' },
                blocks: [{ block_id: 'block:dead_b', flavor: 'kore.browser.view', panel_config: { url: 'http://localhost:1234' } }],
              },
              {
                layer_id: 'layer:flt_dead',
                kind: 'floating',
                bounds: [0.1, 0.1, 0.3, 0.3],
                blocks: [{ block_id: 'block:dead_flt', flavor: 'kore.browser.view', panel_config: { url: 'http://localhost:1235' } }],
              },
            ],
          },
        ],
      },
      SAMPLE_ROSTER,
      { applyFocus: false },
    ).state

    const stale = collectStaleSessionIds(
      s2,
      new Set(['session:alive']),
      ['session:alive', 'session:dead_offline', 'session:dead_tracked_only'],
    )
    assert.deepEqual(stale.sort(), ['session:dead_offline', 'session:dead_tracked_only'])

    let cleaned = s2
    for (const sid of stale) {
      cleaned = removeSessionFromPaneState(cleaned, sid).state
    }
    assert.equal(cleaned.workspaceOrder.length, 1)
    assert.equal(cleaned.workspaces[cleaned.activeWorkspaceId].v21SessionId, 'session:alive')
    assert.equal(cleaned.floatingPanes.length, 0)
  })

  it('M2: parseV21EventFrame parses session_created events with nested or flat session_id', () => {
    assert.deepEqual(
      parseV21EventFrame({
        t: 'event',
        seq: 70,
        payload: {
          type: 'session_created',
          payload: {
            session: { session_id: 'session:new_one', label: 'cli-created' },
          },
        },
      }),
      { kind: 'session_created', session_id: 'session:new_one' },
    )
    assert.deepEqual(
      parseV21EventFrame({
        t: 'event',
        seq: 71,
        payload: {
          type: 'session_created',
          payload: { session_id: 'session:flat_one' },
        },
      }),
      { kind: 'session_created', session_id: 'session:flat_one' },
    )
  })

  it('M3: authoritative BlockView with omitted panel_config (undefined) clears stale browser url & files selectedFile across reconnect/bootstrap', () => {
    const initial = makeBaseState()
    const populatedView: V21SessionView = {
      revision: 1,
      session_id: 'session:cfg',
      active_window_id: 'window:w1',
      windows: [
        {
          window_id: 'window:w1',
          layers: [
            {
              layer_id: 'layer:t1',
              kind: 'tiled',
              layout: {
                split: {
                  split_id: 's1',
                  direction: 'horizontal',
                  ratio: 0.5,
                  before: { block_id: 'block:b_cfg' },
                  after: { block_id: 'block:f_cfg' },
                },
              },
              blocks: [
                {
                  block_id: 'block:b_cfg',
                  creator_name: 'kore.browser',
                  flavor: 'kore.browser.view',
                  label: 'Old Title',
                  panel_config: { url: 'http://localhost:8080/old', title: 'Stale Config Title' },
                },
                {
                  block_id: 'block:f_cfg',
                  creator_name: 'kore.file',
                  flavor: 'kore.file.browser',
                  panel_config: {
                    node_ip: '10.0.0.1',
                    root: '/repo/old',
                    path: '/repo/old',
                    selected_file: '/repo/old/secret.ts',
                  },
                },
              ],
            },
          ],
        },
      ],
    }

    const hydrated = reconcileSessionView(initial, populatedView, SAMPLE_ROSTER, { applyFocus: false }).state
    const bBefore = Object.values(hydrated.tabs).find((t) => t.blockId === 'block:b_cfg')!
    const fBefore = Object.values(hydrated.tabs).find((t) => t.blockId === 'block:f_cfg')!
    assert.ok(bBefore.kind === 'browser' && bBefore.url === 'http://localhost:8080/old')
    assert.ok(fBefore.kind === 'files' && fBefore.selectedFile === '/repo/old/secret.ts')

    // Offline `block set-config --clear`: Rust omits `panel_config` completely (`undefined` on wire)
    const clearedWireView: V21SessionView = {
      revision: 2,
      session_id: 'session:cfg',
      active_window_id: 'window:w1',
      windows: [
        {
          window_id: 'window:w1',
          layers: [
            {
              layer_id: 'layer:t1',
              kind: 'tiled',
              layout: {
                split: {
                  split_id: 's1',
                  direction: 'horizontal',
                  ratio: 0.5,
                  before: { block_id: 'block:b_cfg' },
                  after: { block_id: 'block:f_cfg' },
                },
              },
              blocks: [
                {
                  block_id: 'block:b_cfg',
                  creator_name: 'kore.browser',
                  flavor: 'kore.browser.view',
                },
                {
                  block_id: 'block:f_cfg',
                  creator_name: 'kore.file',
                  flavor: 'kore.file.browser',
                },
              ],
            },
          ],
        },
      ],
    }

    const reconciled = reconcileSessionView(hydrated, clearedWireView, SAMPLE_ROSTER, { applyFocus: false }).state
    const bAfter = reconciled.tabs[bBefore.id]
    const fAfter = reconciled.tabs[fBefore.id]
    assert.ok(bAfter && bAfter.kind === 'browser')
    assert.equal(bAfter.url, '')
    assert.equal(bAfter.title, undefined)
    assert.ok(fAfter && fAfter.kind === 'files')
    assert.equal(fAfter.root, '/')
    assert.equal(fAfter.path, '/')
    assert.equal(fAfter.selectedFile, undefined)
    assert.equal(fAfter.node_ip, '10.0.0.1')
  })

  it('M5: openSession dedup matches terminal tabs by blockId fallback across both floating panes and workspaces', () => {
    const base = makeBaseState()
    // Workspace tab created from early SessionView before roster arrived -> name is placeholder block_id
    const earlyWsTab = {
      id: 't_early_ws',
      kind: 'terminal' as const,
      blockId: 'block:early-ws-uuid',
      node_ip: '10.0.0.1',
      name: 'block:early-ws-uuid',
      writable: true,
      runtime: 'native-pty',
    }
    const earlyFloatTab = {
      id: 't_early_flt',
      kind: 'terminal' as const,
      blockId: 'block:early-flt-uuid',
      node_ip: '10.0.0.1',
      name: 'block:early-flt-uuid',
      writable: true,
      runtime: 'native-pty',
    }
    const stateWithEarly: PaneState = {
      ...base,
      workspaces: {
        ...base.workspaces,
        ws2: {
          id: 'ws2',
          node_ip: '10.0.0.1',
          cwd: '/workspace',
          layout: {
            root: { type: 'group', groupId: 'g2' },
            groups: { g2: { id: 'g2', tabIds: ['t_early_ws'], activeTabId: 't_early_ws' } },
            tabs: { t_early_ws: earlyWsTab },
            focusedGroupId: 'g2',
            zoomedGroupId: null,
          },
          createdAt: 2000,
          updatedAt: 2000,
        },
      },
      workspaceOrder: ['ws1', 'ws2'],
      floatingPanes: [
        {
          id: 'flt_early',
          tab: earlyFloatTab,
          x: 100,
          y: 100,
          w: 500,
          h: 400,
          minimized: false,
          corner: 'bottom-right',
          zIndex: 31,
        },
      ],
    }

    // Matches floating pane by blockId even when caller provides real PTY name from roster
    const floatHit = findTerminalSessionMatch(stateWithEarly, {
      node_ip: '10.0.0.1',
      name: 'kore-t-flt999',
      blockId: 'block:early-flt-uuid',
    })
    assert.ok(floatHit && floatHit.kind === 'floating')
    assert.equal(floatHit.floatingId, 'flt_early')
    assert.equal(floatHit.tabId, 't_early_flt')

    // Matches workspace tab by blockId even when caller provides real PTY name from roster
    const wsHit = findTerminalSessionMatch(stateWithEarly, {
      node_ip: '10.0.0.1',
      name: 'kore-t-ws999',
      blockId: 'block:early-ws-uuid',
    })
    assert.ok(wsHit && wsHit.kind === 'workspace')
    assert.equal(wsHit.workspaceId, 'ws2')
    assert.equal(wsHit.groupId, 'g2')
    assert.equal(wsHit.tabId, 't_early_ws')

    // Also matches by (node_ip, name) when existing tab has no blockId yet (allowing blockId backfill)
    assert.equal(
      matchesTerminalSession(
        { id: 't_nobid', kind: 'terminal', node_ip: '10.0.0.1', name: 'kore-main', writable: true },
        { node_ip: '10.0.0.1', name: 'kore-main', blockId: 'block:11111111-1111-1111-1111-111111111111' },
      ),
      true,
    )
    // Non-matching session returns null
    assert.equal(
      findTerminalSessionMatch(stateWithEarly, {
        node_ip: '10.0.0.1',
        name: 'kore-unknown',
        blockId: 'block:unknown',
      }),
      null,
    )
  })
})
