import { describe, expect, it } from 'vitest'
import type { TransferItem, TransferJob } from '../../proto/generated'
import type { Change } from './changes'
import { startServerJobChanges } from './serverChanges'

const item = (name: string, status: TransferItem['status'], kind: TransferItem['kind'] = 'file'): TransferItem => ({
  source: `/srv/src/${name}`,
  name,
  kind,
  status,
  conflict: 'ask',
  bytes_total: 1,
  bytes_done: 0,
  files_total: 1,
  files_done: 0,
  files_failed: 0,
  left_out: 0,
})
const job = (kind: TransferJob['kind'], state: TransferJob['state'], items: TransferItem[]): TransferJob => ({
  id: 'j1',
  kind,
  source_node: 'node-a',
  dest_node: 'node-b',
  dest_dir: '/srv/dest',
  state,
  bytes_total: 1,
  bytes_done: 0,
  files_total: 1,
  files_done: 0,
  items,
  created_at_ms: 0,
  updated_at_ms: 0,
})

function setup(initial: TransferJob[]) {
  let jobs = initial
  const listeners = new Set<() => void>()
  const changes: Change[] = []
  const stop = startServerJobChanges({
    getJobs: () => jobs,
    subscribe: (l) => {
      listeners.add(l)
      return () => void listeners.delete(l)
    },
    publish: (c) => changes.push(c),
    loaded: () => true,
  })
  return {
    changes,
    stop,
    set(next: TransferJob[]) {
      jobs = next
      for (const l of listeners) l()
    },
  }
}

describe('startServerJobChanges', () => {
  it('refreshes the destination folder when an item lands, and the source folder for a move', () => {
    const t = setup([job('move', 'running', [item('a.txt', 'running'), item('b.txt', 'pending')])])
    t.changes.length = 0
    t.set([job('move', 'running', [item('a.txt', 'done'), item('b.txt', 'running')])])
    expect(t.changes).toEqual([
      { kind: 'folder', node: 'node-b', dir: '/srv/dest' },
      { kind: 'folder', node: 'node-a', dir: '/srv/src' },
      { kind: 'trash', node: 'node-a' },
    ])
    t.stop()
  })

  it('says nothing about finished jobs in the first list (the history after a reload)', () => {
    const t = setup([job('move', 'done', [item('a.txt', 'done', 'dir')])])
    expect(t.changes).toEqual([])
    t.set([job('move', 'done', [item('a.txt', 'done', 'dir')])])
    expect(t.changes).toEqual([])
    t.stop()
  })

  it('refreshes for a job that is first seen finished later (done elsewhere between two polls)', () => {
    const t = setup([])
    t.set([{ ...job('copy', 'done', [item('a.txt', 'done')]), id: 'j2' }])
    expect(t.changes).toEqual([{ kind: 'folder', node: 'node-b', dir: '/srv/dest' }])
    t.stop()
  })

  it('leaves the source alone for a copy, and refreshes whole nodes for a folder', () => {
    const t = setup([job('copy', 'running', [item('docs', 'running', 'dir')])])
    t.changes.length = 0
    t.set([job('copy', 'running', [item('docs', 'done', 'dir')])])
    expect(t.changes).toEqual([
      { kind: 'folder', node: 'node-b', dir: '/srv/dest' },
      { kind: 'node', node: 'node-b' },
    ])
    t.stop()
  })

  it('says nothing while nothing changed, and once more when the job ends', () => {
    const t = setup([job('copy', 'running', [item('a.txt', 'running')])])
    t.changes.length = 0
    t.set([job('copy', 'running', [item('a.txt', 'running')])])
    expect(t.changes).toEqual([])
    t.set([job('copy', 'failed', [item('a.txt', 'failed')])])
    expect(t.changes).toEqual([{ kind: 'folder', node: 'node-b', dir: '/srv/dest' }])
    t.changes.length = 0
    t.set([job('copy', 'failed', [item('a.txt', 'failed')])])
    expect(t.changes).toEqual([])
    t.stop()
  })
})
