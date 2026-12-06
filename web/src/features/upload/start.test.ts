import { afterEach, describe, expect, it, vi } from 'vitest'
import { ApiError } from '../../api/client'
import { createTransferStore } from '../transfers/jobs'
import { foldersToCreate, startCollected } from './start'

const mkdir = vi.fn()
vi.mock('../fileops/api', () => ({ mkdir: (...a: unknown[]) => mkdir(...a) }))

afterEach(() => mkdir.mockReset())

const base = () => ({
  node: 'node-a',
  dir: '/srv/data',
  store: createTransferStore(),
  resolveConflict: async () => ({ mode: 'cancel' as const }),
  notices: { error: vi.fn() },
})

describe('foldersToCreate', () => {
  it('lists every level once, parents first', () => {
    expect(foldersToCreate(['a/b/c', 'a/x', 'z'])).toEqual(['a', 'z', 'a/b', 'a/x', 'a/b/c'])
  })
})

describe('startCollected', () => {
  it('creates empty folders (and their parents) with the mkdir call, skipping ones that exist', async () => {
    mkdir.mockImplementation(async (_n: string, body: { path: string }) => {
      if (body.path === '/srv/data/a') throw new ApiError('conflict', 409, 'exists')
      return {}
    })
    const o = base()
    startCollected({ ...o, collected: { items: [], emptyDirs: ['a/b'], skipped: [] } })
    await vi.waitFor(() => expect(mkdir).toHaveBeenCalledTimes(2))
    expect(mkdir.mock.calls.map((c) => (c[1] as { path: string }).path)).toEqual(['/srv/data/a', '/srv/data/a/b'])
    await new Promise((r) => setTimeout(r, 0))
    expect(o.notices.error).not.toHaveBeenCalled()
    expect(o.store.getSnapshot()).toHaveLength(0) // nothing to upload, no job
  })

  it('tells what could not be read', () => {
    const o = base()
    startCollected({ ...o, collected: { items: [], emptyDirs: [], skipped: ['a.txt', 'b.txt', 'c.txt', 'd.txt'] } })
    expect(o.notices.error).toHaveBeenCalledWith("Couldn't read 4 items, so they were not uploaded: a.txt, b.txt, c.txt and 1 more.")
  })

  it('says so when a folder cannot be created', async () => {
    mkdir.mockRejectedValue(new ApiError('permission_denied', 403, 'no'))
    const o = base()
    startCollected({ ...o, collected: { items: [], emptyDirs: ['a'], skipped: [] } })
    await vi.waitFor(() => expect(o.notices.error).toHaveBeenCalled())
    expect(o.notices.error.mock.calls[0]![0]).toMatch(/Couldn't create the empty folders/)
  })
})
