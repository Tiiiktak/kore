import assert from 'node:assert/strict'
import { describe, it } from 'node:test'
import {
  DICTIONARIES,
  EN,
  ZH_HANS,
  resolveLanguage,
  translate,
  type I18nKey,
} from '../i18n.ts'
import {
  addLocalFloatingPolymorphicBlock,
  applyControlEvent,
  applySessionView,
  closeLocalBlockInModel,
  createEmptyObjectModel,
  describeWindowPanels,
  getFloatingLayers,
  getWindowBlockIds,
  groupSessionsByHostNode,
  insertLocalPolymorphicWindow,
  splitWithLocalPolymorphicBlock,
  updateBlockConfigInModel,
  type ObjectModelState,
} from '../objectModel.ts'
import {
  BROWSER_CREATOR,
  BROWSER_FLAVOR,
  FILE_CREATOR,
  FILE_FLAVOR,
  TERMINAL_CREATOR,
  TERMINAL_SHELL_FLAVOR,
  canonicalPanelFlavor,
  isTerminalFlavor,
  resolvePanelKind,
  type SessionView,
} from '../protocol.ts'
import { panelLayoutSpec } from '../rpc.ts'

function multiFlavorSessionView(): SessionView {
  return {
    revision: 5,
    session_id: 'session:proj-1',
    label: 'kore-web',
    active_window_id: 'window:tab-1',
    windows: [
      {
        window_id: 'window:tab-1',
        label: 'Dev Workspace',
        focused_block_id: 'block:file-1',
        layers: [
          {
            layer_id: 'layer:tiled-1',
            kind: 'tiled',
            bounds: [0, 0, 1, 1],
            layout: {
              rect: [0, 0, 1, 1],
              split: {
                split_id: 'split:sp-1',
                direction: 'horizontal',
                ratio: 0.5,
                before: { rect: [0, 0, 0.5, 1], block_id: 'block:term-1' },
                after: {
                  rect: [0.5, 0, 0.5, 1],
                  split: {
                    split_id: 'split:sp-2',
                    direction: 'vertical',
                    ratio: 0.5,
                    before: { rect: [0.5, 0, 0.5, 0.5], block_id: 'block:file-1' },
                    after: { rect: [0.5, 0.5, 0.5, 0.5], block_id: 'block:browser-1' },
                  },
                },
              },
            },
            blocks: [
              {
                block_id: 'block:term-1',
                label: 'Claude',
                creator_name: TERMINAL_CREATOR,
                flavor: TERMINAL_SHELL_FLAVOR,
              },
              {
                block_id: 'block:file-1',
                label: 'Files',
                creator_name: FILE_CREATOR,
                flavor: FILE_FLAVOR,
                panel_config: { path: '/repo/kore' },
              },
              {
                block_id: 'block:browser-1',
                label: 'Preview',
                creator_name: BROWSER_CREATOR,
                flavor: BROWSER_FLAVOR,
                panel_config: { url: 'http://127.0.0.1:5173' },
              },
            ],
          },
        ],
      },
    ],
  }
}

describe('Polymorphic Panel Flavors & Wire Schema Compatibility', () => {
  it('resolves terminal, file, browser, and custom flavors matching Rust v2.1 schema', () => {
    assert.equal(resolvePanelKind(undefined), 'terminal')
    assert.equal(resolvePanelKind({ flavor: 'terminal' }), 'terminal')
    assert.equal(resolvePanelKind({ flavor: 'shell' }), 'terminal')
    assert.equal(resolvePanelKind({ flavor: 'kore.terminal.shell' }), 'terminal')
    assert.equal(resolvePanelKind({ flavor: 'com.superlogical.terminal.shell' }), 'terminal')
    assert.equal(resolvePanelKind({ creator_name: 'com.superlogical.terminal' }), 'terminal')

    assert.equal(resolvePanelKind({ flavor: 'file' }), 'file')
    assert.equal(resolvePanelKind({ flavor: 'kore.file' }), 'file')
    assert.equal(resolvePanelKind({ flavor: 'kore.file.browser' }), 'file')
    assert.equal(resolvePanelKind({ creator_name: 'kore.file' }), 'file')

    assert.equal(resolvePanelKind({ flavor: 'browser' }), 'browser')
    assert.equal(resolvePanelKind({ flavor: 'kore.browser' }), 'browser')
    assert.equal(resolvePanelKind({ flavor: 'kore.browser.view' }), 'browser')
    assert.equal(resolvePanelKind({ creator_name: 'kore.browser' }), 'browser')

    assert.equal(resolvePanelKind({ flavor: 'kore.panel.metrics' }), 'custom')
    assert.equal(canonicalPanelFlavor('file'), 'file')
    assert.equal(canonicalPanelFlavor('kore.file.browser'), 'file')
    assert.equal(canonicalPanelFlavor('browser'), 'browser')
    assert.equal(canonicalPanelFlavor('terminal'), TERMINAL_SHELL_FLAVOR)
    assert.equal(isTerminalFlavor('terminal'), true)
    assert.equal(isTerminalFlavor('file'), false)
    assert.equal(isTerminalFlavor('browser'), false)
  })

  it('builds clean panelLayoutSpec payloads for terminal, file, and browser blocks', () => {
    const fileSpec = panelLayoutSpec({
      flavor: 'file',
      label: 'Repo Files',
      panel_config: { path: '/workspace/kore' },
    })
    assert.ok('block' in fileSpec)
    assert.equal(fileSpec.block.flavor, 'file')
    assert.equal(fileSpec.block.label, 'Repo Files')
    assert.deepEqual(fileSpec.block.panel_config, { path: '/workspace/kore' })
    assert.equal(fileSpec.block.options, undefined)

    const browserSpec = panelLayoutSpec({
      flavor: 'browser',
      label: 'Localhost',
      panel_config: { url: 'http://127.0.0.1:3000' },
    })
    assert.ok('block' in browserSpec)
    assert.equal(browserSpec.block.flavor, 'browser')
    assert.deepEqual(browserSpec.block.panel_config, { url: 'http://127.0.0.1:3000' })
    assert.equal(browserSpec.block.options, undefined)

    const termSpec = panelLayoutSpec({
      flavor: 'terminal',
      cwd: '/repo',
      provider: 'claude',
      command: ['claude'],
    })
    assert.ok('block' in termSpec)
    assert.equal(termSpec.block.flavor, TERMINAL_SHELL_FLAVOR)
    assert.deepEqual(termSpec.block.options, { cwd: '/repo', provider: 'claude', command: ['claude'] })
    assert.equal(termSpec.block.panel_config, undefined)
  })

  it('updates panel_config via optimistic merge/replace and block_config_changed control events', () => {
    let model = applySessionView(createEmptyObjectModel(), multiFlavorSessionView())

    // Optimistic merge preserves existing keys while adding selected_file
    model = updateBlockConfigInModel(
      model,
      'session:proj-1',
      'block:file-1',
      { selected_file: '/repo/kore/README.md' },
      true,
    )
    const fileBlock = model.views['session:proj-1'].windows[0].layers[0].blocks[1]
    assert.deepEqual(fileBlock.panel_config, {
      path: '/repo/kore',
      selected_file: '/repo/kore/README.md',
    })

    // Control event `block_config_changed` replaces browser url cleanly
    const evRes = applyControlEvent(model, {
      type: 'session_event',
      payload: {
        session_id: 'session:proj-1',
        event: {
          type: 'block_config_changed',
          payload: {
            block_id: 'block:browser-1',
            panel_config: { url: 'http://127.0.0.1:8080/dashboard' },
          },
        },
      },
    })
    const browserBlock = evRes.model.views['session:proj-1'].windows[0].layers[0].blocks[2]
    assert.deepEqual(browserBlock.panel_config, { url: 'http://127.0.0.1:8080/dashboard' })

    // Clearing panel_config via null omits config
    const cleared = updateBlockConfigInModel(evRes.model, 'session:proj-1', 'block:browser-1', null, false)
    assert.equal(cleared.views['session:proj-1'].windows[0].layers[0].blocks[2].panel_config, undefined)
  })

  it('supports client-local fallback polymorphic split, tab, and floating panels without hijacking stage', () => {
    let model = applySessionView(createEmptyObjectModel(), multiFlavorSessionView())

    // Split local file panel below browser-1
    model = splitWithLocalPolymorphicBlock(model, {
      sessionId: 'session:proj-1',
      windowId: 'window:tab-1',
      anchorBlockId: 'block:browser-1',
      blockId: 'local:block:f2',
      splitId: 'local:split:s3',
      direction: 'vertical',
      flavor: 'file',
      label: 'Docs',
      panelConfig: { path: '/repo/docs' },
    })
    const win = model.views['session:proj-1'].windows[0]
    assert.deepEqual(getWindowBlockIds(win), [
      'block:term-1',
      'block:file-1',
      'block:browser-1',
      'local:block:f2',
    ])
    assert.equal(win.focused_block_id, 'local:block:f2')

    // Add local floating browser panel
    model = addLocalFloatingPolymorphicBlock(model, {
      sessionId: 'session:proj-1',
      windowId: 'window:tab-1',
      layerId: 'local:layer:fl1',
      blockId: 'local:block:bfloat',
      bounds: [0.2, 0.15, 0.5, 0.5],
      flavor: 'browser',
      panelConfig: { url: 'http://127.0.0.1:4000' },
    })
    assert.equal(getFloatingLayers(model.views['session:proj-1'].windows[0]).length, 1)

    // Close local fallback block cleanly
    model = closeLocalBlockInModel(model, 'session:proj-1', 'local:block:f2')
    assert.equal(
      getWindowBlockIds(model.views['session:proj-1'].windows[0]).includes('local:block:f2'),
      false,
    )

    // Insert a standalone local polymorphic tab
    model = insertLocalPolymorphicWindow(model, {
      sessionId: 'session:proj-1',
      windowId: 'local:window:w2',
      blockId: 'local:block:br2',
      layerId: 'local:layer:l2',
      flavor: 'browser',
      label: 'API Docs',
      panelConfig: { url: 'http://127.0.0.1:8198/docs' },
    })
    assert.equal(model.views['session:proj-1'].windows.length, 2)
    assert.equal(model.views['session:proj-1'].active_window_id, 'local:window:w2')
  })
})

describe('Unified 4-Level Hierarchy (Host Node -> Session -> Tab -> Panel)', () => {
  it('groups local and federated remote sessions under their Host Nodes and filters by path/url', () => {
    let model: ObjectModelState = {
      ...createEmptyObjectModel(),
      serverStatus: { host_id: 'mac-local', node_id: 'node-local', version: '2.1.0' },
      hosts: [
        {
          id: 'h-gpu',
          label: 'GPU-Cluster',
          host_id: 'gpu-01',
          node_id: 'node-gpu',
          endpoints: ['https://gpu-01.internal:8198'],
          online: true,
        },
      ],
    }
    model = applySessionView(model, multiFlavorSessionView())
    model = applySessionView(model, {
      revision: 3,
      session_id: 'session:gpu-train',
      label: 'llm-training',
      active_window_id: 'window:g1',
      windows: [
        {
          window_id: 'window:g1',
          label: 'Run 42',
          focused_block_id: 'block:g1',
          layers: [
            {
              layer_id: 'layer:gt1',
              kind: 'tiled',
              bounds: [0, 0, 1, 1],
              layout: { rect: [0, 0, 1, 1], block_id: 'block:g1' },
              blocks: [
                {
                  block_id: 'block:g1',
                  label: 'train.py',
                  host_id: 'gpu-01',
                  node_id: 'node-gpu',
                  flavor: TERMINAL_SHELL_FLAVOR,
                },
              ],
            },
          ],
        },
      ],
    })

    const groups = groupSessionsByHostNode({
      model,
      localLabel: 'MacBook Pro',
      localStatus: 'online',
      savedProfiles: [
        { id: 'prof-local', name: 'MacBook Pro', baseUrl: 'http://127.0.0.1:8198' },
        { id: 'prof-prod', name: 'Prod Bastion', baseUrl: 'https://bastion.example.com' },
      ],
      activeProfileId: 'prof-local',
    })

    assert.equal(groups.length, 3)
    assert.equal(groups[0].label, 'MacBook Pro')
    assert.equal(groups[0].isLocal, true)
    assert.deepEqual(groups[0].sessions.map((s) => s.session_id), ['session:proj-1'])

    assert.equal(groups[1].label, 'GPU-Cluster')
    assert.equal(groups[1].targetHost, 'node-gpu')
    assert.deepEqual(groups[1].sessions.map((s) => s.session_id), ['session:gpu-train'])

    assert.equal(groups[2].label, 'Prod Bastion')
    assert.equal(groups[2].profileId, 'prof-prod')

    // Search query matches polymorphic panel_config.url inside Tab
    const urlFiltered = groupSessionsByHostNode({
      model,
      localLabel: 'MacBook Pro',
      localStatus: 'online',
      searchQuery: '5173',
    })
    assert.equal(urlFiltered.length, 1)
    assert.equal(urlFiltered[0].sessions[0].session_id, 'session:proj-1')
  })

  it('describes multi-panel Tabs with Terminal/Agent, File, and Browser descriptors for stacked icons', () => {
    const view = multiFlavorSessionView()
    const win = view.windows[0]
    const providers = new Map([['block:term-1', 'claude']])
    const panels = describeWindowPanels(win, {}, providers)

    assert.equal(panels.length, 3)
    assert.equal(panels[0].kind, 'terminal')
    assert.equal(panels[0].program, 'claude')
    assert.equal(panels[0].focused, false)

    assert.equal(panels[1].kind, 'file')
    assert.equal(panels[1].focused, true)

    assert.equal(panels[2].kind, 'browser')
    assert.equal(panels[2].focused, false)
  })
})

describe('Bilingual i18n (zh-Hans + en) Parity & Resolution', () => {
  it('enforces 100% key parity and non-empty strings across zh-Hans and en dictionaries', () => {
    const zhKeys = Object.keys(ZH_HANS).sort()
    const enKeys = Object.keys(EN).sort()
    assert.deepEqual(zhKeys, enKeys)

    for (const key of zhKeys as I18nKey[]) {
      assert.ok(ZH_HANS[key].trim().length > 0, `Empty zh-Hans string for ${key}`)
      assert.ok(EN[key].trim().length > 0, `Empty en string for ${key}`)
    }
    assert.ok(DICTIONARIES['zh-Hans']['hierarchy.node'] === '节点')
    assert.ok(DICTIONARIES.en['hierarchy.node'] === 'Node')
    assert.ok(DICTIONARIES['zh-Hans']['hierarchy.session'] === '项目')
    assert.ok(DICTIONARIES.en['hierarchy.session'] === 'Session')
    assert.ok(DICTIONARIES['zh-Hans']['hierarchy.tab'] === '标签页')
    assert.ok(DICTIONARIES.en['hierarchy.tab'] === 'Tab')
    assert.ok(DICTIONARIES['zh-Hans']['flavor.file'] === '文件')
    assert.ok(DICTIONARIES.en['flavor.file'] === 'Files')
    assert.ok(DICTIONARIES['zh-Hans']['flavor.browser'] === '浏览器')
    assert.ok(DICTIONARIES.en['flavor.browser'] === 'Browser')
  })

  it('resolves language preference and interpolates template parameters cleanly', () => {
    assert.equal(resolveLanguage('zh-Hans', 'en-US'), 'zh-Hans')
    assert.equal(resolveLanguage('en', 'zh-CN'), 'en')
    assert.equal(resolveLanguage('system', 'zh-CN'), 'zh-Hans')
    assert.equal(resolveLanguage('system', 'en-US'), 'en')
    assert.equal(resolveLanguage('system', 'ja-JP'), 'en')

    assert.equal(translate('zh-Hans', 'sidebar.panelCount', { count: 3 }), '3 个面板')
    assert.equal(translate('en', 'sidebar.panelCount', { count: 3 }), '3 panels')
  })
})
