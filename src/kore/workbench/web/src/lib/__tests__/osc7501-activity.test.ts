import { describe, it } from 'node:test'
import assert from 'node:assert/strict'
import { extractProgramStatusRecords } from '../program-status.ts'
import type { Session } from '../types.ts'

describe('OSC 7501 program_status extractor', () => {
  it('maps Rust daemon program_status records with exact priority, progress, and kind', () => {
    const sessions: Session[] = [
      {
        name: 'kore-t-agent1',
        node_ip: '198.51.100.10',
        state: 'waiting',
        state_since: 1700000000,
        writable: true,
        detected_provider: 'claude',
        program_status: {
          activity: 'blocked',
          records: [
            {
              id: 'perm-1',
              state: 'blocked',
              kind: 'permission',
              progress: 45,
              app: 'claude',
              title: 'Approve Bash',
              msg: 'Run cargo test',
            },
            {
              id: 'idle-empty',
              state: 'idle',
            },
          ],
        },
      },
      {
        name: 'kore-t-worker',
        node_ip: '198.51.100.10',
        state: 'busy',
        writable: true,
        detected_provider: 'agy',
        program_status: {
          activity: 'working',
          records: [
            {
              id: 'build',
              state: 'working',
              progress: 80,
              title: 'Compiling kore-cli',
            },
          ],
        },
      },
    ]

    const recs = extractProgramStatusRecords(sessions)
    assert.equal(recs.length, 2)

    assert.equal(recs[0].session_key, '198.51.100.10/kore-t-agent1')
    assert.equal(recs[0].state, 'blocked')
    assert.equal(recs[0].kind, 'permission')
    assert.equal(recs[0].progress, 45)
    assert.equal(recs[0].priority, 100)
    assert.equal(recs[0].title, 'Approve Bash')

    assert.equal(recs[1].session_key, '198.51.100.10/kore-t-worker')
    assert.equal(recs[1].state, 'working')
    assert.equal(recs[1].progress, 80)
    assert.equal(recs[1].app, 'agy')
    assert.equal(recs[1].priority, 40)
  })
})
