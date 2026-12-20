import assert from 'node:assert/strict'
import { describe, it } from 'node:test'
import {
  applyBootstrap,
  applyControlEvent,
  applySessionView,
  applyTermMetadataEvent,
  balanceLayoutRatios,
  collectBalancedSplitUpdates,
  createEmptyObjectModel,
  findBlockLocation,
  findSplitAdjacentBlocks,
  getActiveWindowView,
  getFloatingLayers,
  getTiledLayer,
  getWindowBlockIds,
  groupBlocksByActivity,
  recordFocusPlace,
  resolveBlockHostStatus,
  updateSplitRatioInLayout,
} from '../objectModel.ts'
import type { BootstrapResponse, SessionView } from '../protocol.ts'

function sampleSessionView(rev = 10): SessionView {
  return {
    revision: rev,
    session_id: 'session:s1',
    label: 'main',
    active_window_id: 'window:w1',
    windows: [
      {
        window_id: 'window:w1',
        label: 'Editor',
        focused_block_id: 'block:b1',
        tiled_zoomed_block_id: null,
        zoomed_block_id: null,
        layers: [
          {
            layer_id: 'layer:tiled-1',
            kind: 'tiled',
            bounds: [0, 0, 1, 1],
            layout: {
              rect: [0, 0, 1, 1],
              split: {
                split_id: 'split:sp1',
                direction: 'horizontal',
                ratio: 0.5,
                before: { rect: [0, 0, 0.5, 1], block_id: 'block:b1' },
                after: { rect: [0.5, 0, 0.5, 1], block_id: 'block:b2' },
              },
            },
            blocks: [
              { block_id: 'block:b1', label: 'shell-1', creator_name: 'kore.terminal' },
              { block_id: 'block:b2', label: 'agent-1', creator_name: 'kore.terminal' },
            ],
          },
          {
            layer_id: 'layer:float-1',
            kind: 'floating',
            bounds: [0.2, 0.15, 0.5, 0.5],
            layout: { rect: [0.2, 0.15, 0.5, 0.5], block_id: 'block:b3' },
            blocks: [{ block_id: 'block:b3', label: 'scratch', creator_name: 'kore.terminal' }],
          },
        ],
      },
      {
        window_id: 'window:w2',
        label: 'Logs',
        focused_block_id: 'block:b4',
        layers: [
          {
            layer_id: 'layer:tiled-2',
            kind: 'tiled',
            bounds: [0, 0, 1, 1],
            layout: { rect: [0, 0, 1, 1], block_id: 'block:b4' },
            blocks: [{ block_id: 'block:b4', label: 'tail', creator_name: 'kore.terminal' }],
          },
        ],
      },
    ],
  }
}

describe('v2.1 Object Model Store (Sessions, Windows, Layers, Splits, Focus)', () => {
  it('bootstraps sessions, preserves window-scoped isolation, and rejects stale revisions', () => {
    const boot: BootstrapResponse = {
      client_id: 'client:1',
      server_status: { version: '2.1.0', boot_id: 'boot-1' },
      attach_all: { sessions: [{ session_id: 'session:s1', label: 'main' }] },
      selected_session: {
        session: { session_id: 'session:s1', label: 'main' },
        view: sampleSessionView(10),
      },
    }
    let model = applyBootstrap(createEmptyObjectModel(), boot)
    assert.equal(model.activeSessionId, 'session:s1')

    const w1 = getActiveWindowView(model)
    assert.ok(w1)
    if (!w1) throw new Error('expected active window')
    assert.equal(w1.window_id, 'window:w1')
    // Strictly window-scoped: w1 has b1, b2, b3 — NEVER b4 from w2!
    assert.deepEqual(getWindowBlockIds(w1), ['block:b1', 'block:b2', 'block:b3'])
    assert.equal(getTiledLayer(w1)?.layer_id, 'layer:tiled-1')
    assert.equal(getFloatingLayers(w1).length, 1)

    // Stale revision 9 must be ignored
    const stale = sampleSessionView(9)
    stale.label = 'stale-label'
    model = applySessionView(model, stale)
    assert.equal(model.views['session:s1'].revision, 10)
    assert.equal(model.views['session:s1'].label, 'main')

    // Newer revision 11 applies
    const newer = sampleSessionView(11)
    newer.label = 'updated'
    model = applySessionView(model, newer)
    assert.equal(model.views['session:s1'].revision, 11)
    assert.equal(model.views['session:s1'].label, 'updated')
  })

  it('resolves split adjacent blocks for session.resize_pane and updates split ratio optimistically', () => {
    const view = sampleSessionView(10)
    const tiled = getTiledLayer(view.windows[0])
    const adj = findSplitAdjacentBlocks(tiled?.layout, 'split:sp1')
    assert.deepEqual(adj, {
      direction: 'horizontal',
      beforeBlockId: 'block:b1',
      afterBlockId: 'block:b2',
    })

    const resized = updateSplitRatioInLayout(tiled!.layout, 'split:sp1', 0.72)
    assert.equal(resized?.split?.ratio, 0.72)
  })

  it('tracks focus history and clears unread state on focus', () => {
    let model = applySessionView(createEmptyObjectModel(), sampleSessionView(10))
    // Mark b2 blocked while unfocused (b1 is focused) -> unread becomes true
    model = applyTermMetadataEvent(model, 'block:b2', {
      type: 'program_status',
      record: { id: 'root', state: 'blocked', kind: 'permission', app: 'claude', msg: 'Approve tool?' },
    }).model
    assert.equal(model.blockMeta['block:b2'].unread, true)

    // Focus b2 -> recorded in focusHistory & unread cleared
    model = recordFocusPlace(model, { sessionId: 'session:s1', windowId: 'window:w1', blockId: 'block:b2' })
    assert.equal(model.focusHistory.length, 1)
    assert.equal(model.blockMeta['block:b2'].unread, false)

    // Duplicate consecutive push is ignored
    model = recordFocusPlace(model, { sessionId: 'session:s1', windowId: 'window:w1', blockId: 'block:b2' })
    assert.equal(model.focusHistory.length, 1)

    const loc = findBlockLocation(model, 'block:b3')
    assert.equal(loc?.layerKind, 'floating')
    assert.equal(loc?.windowId, 'window:w1')
  })

  it('applies control events for session/window/host changes and flags stale views', () => {
    let model = applySessionView(createEmptyObjectModel(), sampleSessionView(10))

    // session_view_changed with higher revision flags staleSessionIds
    const r1 = applyControlEvent(model, {
      type: 'session_event',
      payload: {
        session_id: 'session:s1',
        event: { type: 'session_view_changed', payload: { revision: 12 } },
      },
    })
    assert.deepEqual(r1.staleSessionIds, ['session:s1'])

    // active_window_changed switches active window immediately
    const r2 = applyControlEvent(r1.model, {
      type: 'session_event',
      payload: {
        session_id: 'session:s1',
        event: { type: 'active_window_changed', payload: { window_id: 'window:w2' } },
      },
    })
    assert.equal(r2.model.views['session:s1'].active_window_id, 'window:w2')

    // session_destroyed removes session
    const r3 = applyControlEvent(r2.model, {
      type: 'session_destroyed',
      payload: { session_id: 'session:s1' },
    })
    assert.equal(r3.model.sessions.length, 0)
    assert.equal(r3.model.activeSessionId, null)
  })
})

describe('OSC 7501 / OSC 133 / Progress / Notification State Projection', () => {
  it('enforces OSC 7501 priority (blocked > error > working > done > idle) and hierarchical clear', () => {
    let model = applySessionView(createEmptyObjectModel(), sampleSessionView(10))

    // Root working
    model = applyControlEvent(model, {
      type: 'session_event',
      payload: {
        session_id: 'session:s1',
        event: {
          type: 'block_event',
          payload: {
            block_id: 'block:b2',
            creator_name: 'kore.terminal',
            name: 'program_status_changed',
            payload: {
              id: 'root',
              reason: 'report',
              record: { id: 'root', state: 'working', progress: 35, app: 'cargo', msg: 'compiling' },
            },
          },
        },
      },
    }).model
    assert.equal(model.blockMeta['block:b2'].activityState, 'working')

    // Child blocked overrides root working
    model = applyControlEvent(model, {
      type: 'session_event',
      payload: {
        session_id: 'session:s1',
        event: {
          type: 'block_event',
          payload: {
            block_id: 'block:b2',
            creator_name: 'kore.terminal',
            name: 'program_status_changed',
            payload: {
              id: 'root/child',
              reason: 'report',
              record: { id: 'root/child', state: 'blocked', kind: 'question', app: 'claude', msg: 'Confirm?' },
            },
          },
        },
      },
    }).model
    assert.equal(model.blockMeta['block:b2'].activityState, 'blocked')

    // Group blocks by activity puts b2 in blocked and others in idle
    const grouped = groupBlocksByActivity(model)
    assert.equal(grouped.blocked.length, 1)
    assert.equal(grouped.blocked[0].blockId, 'block:b2')
    assert.equal(grouped.idle.length, 3)

    // Clear root removes both root and root/child
    model = applyTermMetadataEvent(model, 'block:b2', {
      type: 'program_status',
      record: { id: 'root', state: 'clear', app: '', title: '', message: '' },
    }).model
    assert.equal(model.blockMeta['block:b2'].activityState, 'idle')
    assert.deepEqual(model.blockMeta['block:b2'].programStatuses, {})
  })

  it('projects OSC 133 semantic_prompt, OSC 9;4 progress, and desktop_notification', () => {
    let model = applySessionView(createEmptyObjectModel(), sampleSessionView(10))

    // OSC 133 command_end with non-zero exit code
    model = applyTermMetadataEvent(model, 'block:b1', {
      type: 'semantic_prompt',
      kind: 'command_end',
      exit_code: 127,
      command: 'nonexistent',
    }).model
    assert.equal(model.blockMeta['block:b1'].semanticPrompt?.phase, 'command_end')
    assert.equal(model.blockMeta['block:b1'].semanticPrompt?.exitCode, 127)

    // OSC 9;4 progress set then clear
    model = applyTermMetadataEvent(model, 'block:b1', {
      type: 'progress',
      state: 'set',
      progress: 68,
    }).model
    assert.equal(model.blockMeta['block:b1'].progress?.progress, 68)

    model = applyTermMetadataEvent(model, 'block:b1', {
      type: 'progress',
      state: 'clear',
    }).model
    assert.equal(model.blockMeta['block:b1'].progress, null)

    // Desktop notification emits side-effect payload and marks unfocused pane unread
    const noteRes = applyTermMetadataEvent(model, 'block:b4', {
      type: 'notification',
      title: 'Build Finished',
      body: 'All 42 tests passed',
    })
    assert.deepEqual(noteRes.desktopNotification, {
      title: 'Build Finished',
      body: 'All 42 tests passed',
    })
    assert.equal(noteRes.model.blockMeta['block:b4'].unread, true)
  })

  it('projects OSC 7577 program_resume_changed and bell block_events', () => {
    let model = applySessionView(createEmptyObjectModel(), sampleSessionView(10))

    // OSC 7577 program_resume_changed via control block_event
    model = applyControlEvent(model, {
      type: 'session_event',
      payload: {
        session_id: 'session:s1',
        event: {
          type: 'block_event',
          payload: {
            block_id: 'block:b2',
            creator_name: 'kore.terminal',
            name: 'program_resume_changed',
            payload: {
              reason: 'osc_7577',
              records: [{ id: 'claude-1', app: 'claude', title: 'Fix auth' }],
            },
          },
        },
      },
    }).model
    assert.equal(model.blockMeta['block:b2'].programResume?.records.length, 1)
    assert.equal(model.blockMeta['block:b2'].programResume?.reason, 'osc_7577')

    // Clearing program_resume via empty records
    model = applyTermMetadataEvent(model, 'block:b2', {
      type: 'program_resume',
      reason: 'exit',
      records: [],
    }).model
    assert.equal(model.blockMeta['block:b2'].programResume, null)

    // Bell on unfocused block b2 increments count, sets lastBellAt, marks unread
    model = applyControlEvent(model, {
      type: 'session_event',
      payload: {
        session_id: 'session:s1',
        event: {
          type: 'block_event',
          payload: {
            block_id: 'block:b2',
            creator_name: 'kore.terminal',
            name: 'bell',
            payload: {},
          },
        },
      },
    }).model
    assert.equal(model.blockMeta['block:b2'].bellCount, 1)
    assert.ok(typeof model.blockMeta['block:b2'].lastBellAt === 'number')
    assert.equal(model.blockMeta['block:b2'].unread, true)

    // Bell on focused block b1 increments count without setting unread
    model = applyTermMetadataEvent(model, 'block:b1', { type: 'bell' }).model
    assert.equal(model.blockMeta['block:b1'].bellCount, 1)
    assert.equal(model.blockMeta['block:b1'].unread, false)
  })

  it('computes balanced ratios for nested v2.1 splits and resolves federated remote host status', () => {
    const unbalancedThreeCol = {
      rect: [0, 0, 1, 1] as [number, number, number, number],
      split: {
        split_id: 'sp-outer',
        direction: 'horizontal' as const,
        ratio: 0.7,
        before: { rect: [0, 0, 0.7, 1] as [number, number, number, number], block_id: 'b1' },
        after: {
          rect: [0.7, 0, 0.3, 1] as [number, number, number, number],
          split: {
            split_id: 'sp-inner',
            direction: 'horizontal' as const,
            ratio: 0.25,
            before: { rect: [0.7, 0, 0.1, 1] as [number, number, number, number], block_id: 'b2' },
            after: { rect: [0.8, 0, 0.2, 1] as [number, number, number, number], block_id: 'b3' },
          },
        },
      },
    }

    const updates = collectBalancedSplitUpdates(unbalancedThreeCol)
    assert.equal(updates.length, 2)
    assert.equal(updates[0].splitId, 'sp-outer')
    assert.equal(updates[0].beforeBlockId, 'b1')
    assert.equal(updates[0].afterBlockId, 'b2')
    assert.equal(updates[0].ratio, 0.333)
    assert.equal(updates[1].splitId, 'sp-inner')
    assert.equal(updates[1].ratio, 0.5)

    const balanced = balanceLayoutRatios(unbalancedThreeCol)
    assert.equal(balanced?.split?.ratio, 0.333)
    assert.equal(balanced?.split?.after.split?.ratio, 0.5)

    // Federated block host badge & unreachable resolution
    const model = {
      ...createEmptyObjectModel(),
      serverStatus: { host_id: 'local-mac', node_id: 'node_local' },
      hosts: [
        { id: 'h-gpu', label: 'GPU-01', host_id: 'gpu-01', node_id: 'node_gpu', endpoints: [], online: true },
      ],
      hostReachability: { node_gpu: false },
    }
    assert.deepEqual(
      resolveBlockHostStatus({ block_id: 'b1', label: 'sh', host_id: 'local-mac' }, model),
      { hostLabel: null, reachable: true },
    )
    assert.deepEqual(
      resolveBlockHostStatus({ block_id: 'b2', label: 'train', host_id: 'gpu-01', node_id: 'node_gpu' }, model),
      { hostLabel: 'GPU-01', reachable: false },
    )
  })
})
