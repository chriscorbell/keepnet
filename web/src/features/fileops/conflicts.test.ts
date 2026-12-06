import { describe, expect, it, vi } from 'vitest'
import type { ConflictMode, FileEntry, ItemResult } from '../../proto/generated'
import { entry } from '../browser/testData'
import { createConflictPolicy, runWithConflicts } from './conflicts'
import type { ConflictChoice, ConflictInfo, ConflictResolver } from './conflictTypes'

const info = (name: string, remaining = 0): ConflictInfo => ({
  operation: 'copy',
  node: 'node-a',
  destDir: '/srv/dest',
  name,
  existing: entry(name, {}, '/srv/dest'),
  incoming: { name, kind: 'file' },
  remaining,
})

describe('createConflictPolicy', () => {
  it('asks every time until the user ticks apply to all', async () => {
    const answers: ConflictChoice[] = [
      { mode: 'replace', applyToAll: false },
      { mode: 'skip', applyToAll: true },
    ]
    const resolver = vi.fn<ConflictResolver>(async () => answers.shift()!)
    const policy = createConflictPolicy(resolver)
    expect(await policy(info('a'))).toBe('replace')
    expect(await policy(info('b'))).toBe('skip')
    expect(await policy(info('c'))).toBe('skip')
    expect(await policy(info('d'))).toBe('skip')
    expect(resolver).toHaveBeenCalledTimes(2)
  })

  it('stays cancelled after a cancel', async () => {
    const resolver = vi.fn<ConflictResolver>(async () => ({ mode: 'cancel' }))
    const policy = createConflictPolicy(resolver)
    expect(await policy(info('a'))).toBe('cancel')
    expect(await policy(info('b'))).toBe('cancel')
    expect(resolver).toHaveBeenCalledTimes(1)
  })

  it('keeps a separate memory per policy (one per batch)', async () => {
    const resolver = vi.fn<ConflictResolver>(async () => ({ mode: 'keep_both', applyToAll: true }))
    await createConflictPolicy(resolver)(info('a'))
    await createConflictPolicy(resolver)(info('b'))
    expect(resolver).toHaveBeenCalledTimes(2)
  })
})

/** A fake node: names in `taken` conflict unless the mode says otherwise. */
function fakeSend(taken: string[], opts: { failOn?: string; stopAfter?: number } = {}) {
  const calls: Array<{ names: string[]; mode: ConflictMode }> = []
  const send = async (items: FileEntry[], mode: ConflictMode): Promise<ItemResult[]> => {
    calls.push({ names: items.map((i) => i.name), mode })
    const out: ItemResult[] = []
    for (const item of items) {
      if (opts.stopAfter !== undefined && out.length >= opts.stopAfter) break
      const existing = entry(item.name, {}, '/srv/dest')
      if (item.name === opts.failOn) {
        out.push({ source: item.path, status: 'failed', error: { code: 'permission_denied', message: 'no' } })
      } else if (!taken.includes(item.name)) {
        out.push({ source: item.path, status: 'done', entry: existing })
      } else if (mode === 'ask') {
        out.push({ source: item.path, status: 'conflict', existing })
      } else if (mode === 'skip') {
        out.push({ source: item.path, status: 'skipped', existing })
      } else {
        out.push({ source: item.path, status: 'done', entry: existing })
      }
    }
    return out
  }
  return { send, calls }
}

const items = ['a', 'b', 'c', 'd'].map((n) => entry(n, {}, '/srv/src'))
const describe_ = (item: FileEntry) => ({
  operation: 'copy' as const,
  node: 'node-a',
  destDir: '/srv/dest',
  name: item.name,
  incoming: { name: item.name, kind: item.kind },
})

describe('runWithConflicts', () => {
  it('sends everything once when nothing conflicts', async () => {
    const { send, calls } = fakeSend([])
    const policy = vi.fn()
    const out = await runWithConflicts(items, { send, describe: describe_, policy })
    expect(calls).toEqual([{ names: ['a', 'b', 'c', 'd'], mode: 'ask' }])
    expect(out.done).toHaveLength(4)
    expect(policy).not.toHaveBeenCalled()
    expect(out.cancelled).toBe(false)
  })

  it('asks about each conflict with the number still to come, and applies mixed answers grouped by mode', async () => {
    const { send, calls } = fakeSend(['a', 'b', 'c'])
    const answers = ['replace', 'skip', 'keep_both'] as const
    const seen: Array<[string, number]> = []
    const policy = vi.fn(async (i: ConflictInfo) => {
      seen.push([i.name, i.remaining])
      return answers[seen.length - 1]!
    })
    const results: Array<[string, string]> = []
    const out = await runWithConflicts(items, {
      send,
      describe: describe_,
      policy,
      onResult: (item, r) => results.push([item.name, r.status]),
    })
    expect(seen).toEqual([['a', 2], ['b', 1], ['c', 0]])
    // The free item finished in the first pass; skips need no request.
    expect(calls).toEqual([
      { names: ['a', 'b', 'c', 'd'], mode: 'ask' },
      { names: ['a'], mode: 'replace' },
      { names: ['c'], mode: 'keep_both' },
    ])
    expect(out.done.map((d) => d.item.name)).toEqual(['d', 'a', 'c'])
    expect(out.skipped.map((d) => d.item.name)).toEqual(['b'])
    expect(results).toContainEqual(['b', 'skipped'])
  })

  it('apply to all (through the policy) asks once and resends one group', async () => {
    const { send, calls } = fakeSend(['a', 'b', 'c'])
    const resolver = vi.fn<ConflictResolver>(async () => ({ mode: 'keep_both', applyToAll: true }))
    const out = await runWithConflicts(items, { send, describe: describe_, policy: createConflictPolicy(resolver) })
    expect(resolver).toHaveBeenCalledTimes(1)
    expect(calls.at(-1)).toEqual({ names: ['a', 'b', 'c'], mode: 'keep_both' })
    expect(out.done).toHaveLength(4)
  })

  it('cancel stops the batch: earlier answers are not carried out and the rest stays untouched', async () => {
    const { send, calls } = fakeSend(['a', 'b', 'c'])
    const policy = vi.fn().mockResolvedValueOnce('replace').mockResolvedValueOnce('cancel')
    const out = await runWithConflicts(items, { send, describe: describe_, policy })
    expect(out.cancelled).toBe(true)
    expect(calls).toHaveLength(1)
    expect(out.done.map((d) => d.item.name)).toEqual(['d'])
    expect(out.untouched.map((i) => i.name)).toEqual(['b', 'c'])
    expect(policy).toHaveBeenCalledTimes(2)
  })

  it('counts failures separately and keeps going', async () => {
    const { send } = fakeSend([], { failOn: 'b' })
    const out = await runWithConflicts(items, { send, describe: describe_, policy: vi.fn() })
    expect(out.failed.map((f) => f.item.name)).toEqual(['b'])
    expect(out.done).toHaveLength(3)
  })

  it('stops when the sender handled only some items (a cancel in the middle)', async () => {
    const { send } = fakeSend([], { stopAfter: 2 })
    const out = await runWithConflicts(items, { send, describe: describe_, policy: vi.fn() })
    expect(out.cancelled).toBe(true)
    expect(out.done.map((d) => d.item.name)).toEqual(['a', 'b'])
    expect(out.untouched.map((i) => i.name)).toEqual(['c', 'd'])
  })

  it('stops asking once isCancelled turns true', async () => {
    const { send, calls } = fakeSend(['a', 'b'])
    let cancelled = false
    const policy = vi.fn(async () => {
      cancelled = true
      return 'replace' as const
    })
    const out = await runWithConflicts(items, { send, describe: describe_, policy, isCancelled: () => cancelled })
    expect(out.cancelled).toBe(true)
    expect(calls).toHaveLength(1)
    expect(out.untouched.map((i) => i.name)).toEqual(['a', 'b'])
  })

  it('reports a conflict that comes back after a decision as a failure instead of looping', async () => {
    const send = async (batch: FileEntry[]): Promise<ItemResult[]> =>
      batch.map((i) => ({ source: i.path, status: 'conflict' as const, existing: entry(i.name) }))
    const out = await runWithConflicts([items[0]!], { send, describe: describe_, policy: async () => 'replace' })
    expect(out.failed).toHaveLength(1)
    expect(out.failed[0]!.result.error?.code).toBe('conflict')
  })
})
