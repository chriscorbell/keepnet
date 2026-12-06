import { describe, expect, it } from 'vitest'
import type { ItemResult, TrashItem } from '../../proto/generated'
import { entry } from '../browser/testData'
import {
  canUndoRename,
  copiedMessage,
  movedBackMessage,
  movedMessage,
  namesLabel,
  planMoveBack,
  renameUndoTakenMessage,
  renamedBackMessage,
  renamedMessage,
  restoredMessage,
  trashUndoOf,
  trashedMessage,
} from './undo'

const item = (id: string, name = 'a.txt'): TrashItem => ({
  id,
  name,
  original_path: `/srv/${name}`,
  deleted_at_ms: 1,
  kind: 'file',
  category: 'document',
  size: 1,
  trash_dir: '/srv/.keepnet-trash',
})

describe('messages', () => {
  it('names one item and counts several', () => {
    expect(namesLabel(['a.txt'])).toBe('“a.txt”')
    expect(namesLabel(['a', 'b', 'c'])).toBe('3 items')
    expect(movedMessage(['a.txt'], 'Documents')).toBe('Moved “a.txt” to Documents')
    expect(movedMessage(['a', 'b', 'c'], 'Documents')).toBe('Moved 3 items to Documents')
    expect(copiedMessage(['a', 'b', 'c'], 'Documents')).toBe('Copied 3 items to Documents')
    expect(movedBackMessage(['a.txt'])).toBe('Moved “a.txt” back')
    expect(renamedMessage('y.txt')).toBe('Renamed to “y.txt”')
    expect(renamedBackMessage('x.txt')).toBe('Renamed back to “x.txt”')
    expect(renameUndoTakenMessage('x.txt')).toBe('Couldn\'t undo: “x.txt” is taken now')
  })

  it('says what went to the trash and what was deleted for good', () => {
    expect(trashedMessage(['a.txt'], 0)).toBe('Moved “a.txt” to the trash')
    expect(trashedMessage(['a', 'b', 'c'], 0)).toBe('Moved 3 items to the trash')
    expect(trashedMessage(['a.txt'], 1)).toBe('Moved “a.txt” to the trash, and deleted one item permanently')
    expect(trashedMessage([], 2)).toBe('Deleted 2 items permanently')
    expect(trashedMessage([], 0)).toBe('')
  })

  it('says what was restored, and under which name', () => {
    expect(restoredMessage([{ from: 'a.txt', to: 'a.txt' }])).toBe('Restored “a.txt”')
    expect(restoredMessage([{ from: 'a.txt', to: 'a (2).txt' }])).toBe('Restored “a.txt” as “a (2).txt”')
    expect(
      restoredMessage([
        { from: 'a', to: 'a' },
        { from: 'b', to: 'b' },
      ]),
    ).toBe('Restored 2 items')
  })
})

describe('trashUndoOf', () => {
  it('takes the trash ids of the items that went to the trash', () => {
    const results: ItemResult[] = [
      { source: '/srv/a.txt', status: 'done', trash_item: item('t1') },
      { source: '/srv/b.txt', status: 'failed', error: { code: 'io', message: 'x' } },
      { source: '/srv/c.txt', status: 'done', trash_item: item('t2', 'c.txt') },
    ]
    expect(trashUndoOf(results)?.ids).toEqual(['t1', 't2'])
  })

  it('is null when nothing can come back', () => {
    expect(trashUndoOf([])).toBeNull()
    // Permanently deleted items have no trash item.
    expect(trashUndoOf([{ source: '/srv/a.txt', status: 'done' }])).toBeNull()
  })
})

describe('planMoveBack', () => {
  const a = entry('a.txt', {}, '/srv/src')
  const b = entry('b.txt', {}, '/srv/src')
  const c = entry('c.txt', {}, '/srv/other')

  it('groups what moved by the folder it came from, at the place it landed', () => {
    const done = [
      { item: a, result: { source: a.path, status: 'done', entry: { ...a, path: '/srv/dest/a.txt' } } as ItemResult },
      { item: c, result: { source: c.path, status: 'done', entry: { ...c, path: '/srv/dest/c.txt' } } as ItemResult },
      { item: b, result: { source: b.path, status: 'done', entry: { ...b, name: 'b (2).txt', path: '/srv/dest/b (2).txt' } } as ItemResult },
    ]
    const plan = planMoveBack(done, '/srv/dest')
    expect(plan.map((g) => [g.dir, g.entries.map((e) => e.path)])).toEqual([
      ['/srv/src', ['/srv/dest/a.txt', '/srv/dest/b (2).txt']],
      ['/srv/other', ['/srv/dest/c.txt']],
    ])
  })

  it('falls back to the same name in the destination when the node sends no entry', () => {
    const plan = planMoveBack([{ item: a, result: { source: a.path, status: 'done' } }], '/srv/dest')
    expect(plan[0]!.entries[0]!.path).toBe('/srv/dest/a.txt')
  })

  it('is empty for nothing moved', () => {
    expect(planMoveBack([], '/srv/dest')).toEqual([])
  })
})

describe('canUndoRename', () => {
  it('only when the name changed', () => {
    expect(canUndoRename('a.txt', 'b.txt')).toBe(true)
    expect(canUndoRename('a.txt', 'a.txt')).toBe(false)
  })
})
