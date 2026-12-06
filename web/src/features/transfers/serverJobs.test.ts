import { describe, expect, it } from 'vitest'
import type { TransferState } from '../../proto/generated'
import { describeErrorBody, serverJobFields } from './serverJobs'
import { hubItem, hubJob } from './testData'

describe('serverJobFields', () => {
  it('words the title for one item and for several', () => {
    expect(serverJobFields(hubJob()).title).toBe('Copying “a.txt” to node-b')
    expect(serverJobFields(hubJob({ kind: 'move' })).title).toBe('Moving “a.txt” to node-b')
    const three = hubJob({ kind: 'move', items: [hubItem(), hubItem({ name: 'b' }), hubItem({ name: 'c' })] })
    expect(serverJobFields(three).title).toBe('Moving 3 items to photos on node-b')
    expect(serverJobFields({ ...three, dest_dir: '/' }).title).toBe('Moving 3 items to node-b')
  })

  it('maps the state to a status and the controls the user has', () => {
    const f = (state: TransferState) => serverJobFields(hubJob({ state }))
    expect(f('needs_answer')).toMatchObject({ status: 'waiting', canPause: false, canResume: false, canRetry: false })
    expect(f('queued')).toMatchObject({ status: 'queued', canPause: true })
    expect(f('running')).toMatchObject({ status: 'running', canPause: true, canResume: false })
    expect(f('waiting_node')).toMatchObject({ status: 'waiting_node', canPause: true })
    expect(f('paused')).toMatchObject({ status: 'paused', canPause: false, canResume: true })
    expect(f('failed')).toMatchObject({ status: 'failed', canRetry: true, canPause: false })
    expect(f('cancelled')).toMatchObject({ status: 'cancelled', canRetry: true })
    expect(f('done')).toMatchObject({ status: 'done', canRetry: false })
  })

  it('carries node names, ids, times, counts and the current item', () => {
    const job = hubJob({
      current: '/srv/data/photos/IMG_1.jpg',
      bytes_done: 400,
      items: [hubItem({ status: 'done' }), hubItem({ status: 'failed' }), hubItem({ status: 'skipped' }), hubItem({ status: 'running' })],
    })
    expect(serverJobFields(job)).toMatchObject({
      serverId: 'j1',
      node: 'node-a',
      destNode: 'node-b',
      destDir: '/srv/data/photos',
      bytesDone: 400,
      bytesTotal: 1000,
      itemsTotal: 4,
      itemsDone: 1,
      itemsFailed: 1,
      itemsSkipped: 1,
      currentItem: 'IMG_1.jpg',
      createdAt: 1_000,
      finishedAt: null,
    })
    expect(serverJobFields(hubJob({ state: 'done', finished_at_ms: 5_000 })).finishedAt).toBe(5_000)
    expect(serverJobFields(hubJob({ state: 'paused', current: '/x/y' })).currentItem).toBeNull()
  })

  it('has no byte total while queued or scanning', () => {
    expect(serverJobFields(hubJob({ state: 'queued' })).bytesTotal).toBeNull()
    expect(serverJobFields(hubJob({ phase: 'scanning' })).bytesTotal).toBeNull()
    expect(serverJobFields(hubJob({ phase: 'copying' })).bytesTotal).toBe(1000)
  })

  it('names the node a job waits for', () => {
    expect(serverJobFields(hubJob({ state: 'waiting_node', waiting_for: 'node-b' })).waitingFor).toBe('node-b')
    expect(serverJobFields(hubJob({ waiting_for: 'node-b' })).waitingFor).toBeNull()
  })

  it('derives the verification from the phase, the outcome and hash mismatches', () => {
    const v = (over: Parameters<typeof hubJob>[0]) => serverJobFields(hubJob(over)).verification
    expect(v({ phase: 'copying' })).toBeNull()
    expect(v({ phase: 'checking' })).toBe('checking')
    expect(v({ phase: 'verifying' })).toBe('verifying')
    expect(v({ state: 'paused', phase: 'verifying' })).toBeNull()
    expect(v({ state: 'done', files_done: 2 })).toBe('verified')
    expect(v({ state: 'done', files_done: 0 })).toBeNull()
    expect(v({ state: 'failed', items: [hubItem({ status: 'failed', error: { code: 'hash_mismatch', message: 'x' } })] })).toBe('mismatch')
    expect(
      v({ state: 'failed', items: [hubItem({ kind: 'dir', status: 'failed', failures: [{ rel: 'a/b', error: { code: 'hash_mismatch', message: 'x' } }] })] }),
    ).toBe('mismatch')
    expect(v({ state: 'done', files_done: 1, error: { code: 'hash_mismatch', message: 'x' } })).toBe('mismatch')
  })

  it('writes a note for a source that was kept, by reason', () => {
    const kept = (code: 'read_only_path' | 'cannot_trash' | 'stale' | 'invalid_request' | 'io' | 'not_found') =>
      serverJobFields(hubJob({ kind: 'move', state: 'done', items: [hubItem({ status: 'done', source_kept: { code, message: 'm' } })] })).notes
    expect(kept('read_only_path')).toEqual(['Kept “a.txt” on node-a: it is read-only there.'])
    expect(kept('cannot_trash')).toEqual(['Kept “a.txt” on node-a: it has no trash on its drive.'])
    expect(kept('stale')).toEqual(['Kept “a.txt” on node-a: it changed after it was copied.'])
    expect(kept('invalid_request')).toEqual(["Kept “a.txt” on node-a: some items in it weren't copied."])
    expect(kept('io')).toEqual(["Kept “a.txt” on node-a: it couldn't be moved to the trash."])
    // A source that was already gone isn't "kept".
    expect(kept('not_found')).toEqual(["“a.txt” was no longer on node-a after it was copied, so it wasn't moved to the trash."])
  })

  it('counts links and special files that were left out', () => {
    const left = (...n: number[]) => serverJobFields(hubJob({ items: n.map((left_out) => hubItem({ left_out })) })).notes
    expect(left(0)).toEqual([])
    expect(left(1)).toEqual(["1 link or special file wasn't copied."])
    expect(left(1, 1)).toEqual(["2 links or special files weren't copied."])
  })

  it('explains failures in a sentence, naming the item when there are several', () => {
    const err = { code: 'permission_denied' as const, message: 'node-b may not write to /srv/data/photos.' }
    expect(serverJobFields(hubJob({ state: 'failed', error: err })).error).toBe('node-b may not write to /srv/data/photos.')
    expect(serverJobFields(hubJob({ state: 'failed', items: [hubItem({ status: 'failed', error: err })] })).error).toBe(err.message)
    const two = hubJob({ state: 'failed', items: [hubItem(), hubItem({ name: 'b.txt', status: 'failed', error: err })] })
    expect(serverJobFields(two).error).toBe(`“b.txt”: ${err.message}`)
    const folder = hubJob({ state: 'failed', items: [hubItem({ kind: 'dir', status: 'failed', failures: [{ rel: 'x/y.bin', error: err }] })] })
    expect(serverJobFields(folder).error).toBe(`“x/y.bin”: ${err.message}`)
    // A transient problem while retrying shows too; a finished copy shows none.
    expect(serverJobFields(hubJob({ error: { code: 'timeout', message: 'slow' } })).error).toBe('The node took too long to answer.')
    expect(serverJobFields(hubJob({ state: 'done', error: err })).error).toBeNull()
    expect(serverJobFields(hubJob()).error).toBeNull()
  })

  it('falls back to plain wording when the hub sent no message', () => {
    expect(describeErrorBody({ code: 'hash_mismatch', message: '' })).toMatch(/different/)
    expect(describeErrorBody({ code: 'stale', message: '' })).toBe('It kept changing while it was copied.')
    expect(describeErrorBody({ code: 'not_found', message: 'raw' })).toBe('Not found. It may have been moved or deleted.')
    expect(describeErrorBody({ code: 'no_space', message: 'node-b has no space left.' })).toBe('node-b has no space left.')
  })
})
