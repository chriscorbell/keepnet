import { beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError } from '../../api/client'
import { createTransferStore } from './jobs'
import * as server from './server'
import { hubItem, hubJob } from './testData'
import type { JobInit } from './types'

vi.mock('./server', () => ({
  cancelTransfer: vi.fn(() => Promise.resolve()),
  pauseTransfer: vi.fn(() => Promise.resolve()),
  resumeTransfer: vi.fn(() => Promise.resolve()),
  retryTransfer: vi.fn(() => Promise.resolve()),
  deleteTransfer: vi.fn(() => Promise.resolve()),
  clearTransfers: vi.fn(() => Promise.resolve()),
  pollFailures: vi.fn(() => 0),
  refreshServerJobs: vi.fn(() => Promise.resolve()),
}))

const mocked = vi.mocked(server)

function setup() {
  let t = 1_000_000
  const store = createTransferStore({ now: () => t })
  return {
    store,
    tick: (ms: number) => {
      t += ms
    },
  }
}

const localInit: JobInit = { kind: 'upload', title: 'Uploading a.txt', node: 'node-a', destDir: '/d', itemsTotal: 1 }
const flush = () => new Promise<void>((r) => setTimeout(r, 0))

beforeEach(() => {
  vi.clearAllMocks()
})

describe('syncServerJobs', () => {
  it('adds hub jobs as srv-<id>, newest first, in front of local jobs', () => {
    const { store } = setup()
    const local = store.create(localInit, { cancel: vi.fn() })
    store.syncServerJobs([hubJob({ id: 'b' }), hubJob({ id: 'a' })])
    expect(store.getSnapshot().map((j) => j.id)).toEqual(['srv-b', 'srv-a', local])
    expect(store.getSnapshot()[0]).toMatchObject({ serverId: 'b', title: 'Copying “a.txt” to node-b', status: 'running', speedBps: null })
    // A job the hub lists later goes first; known ones keep their place.
    store.syncServerJobs([hubJob({ id: 'c' }), hubJob({ id: 'b' }), hubJob({ id: 'a' })])
    expect(store.getSnapshot().map((j) => j.id)).toEqual(['srv-c', 'srv-b', 'srv-a', local])
  })

  it('updates jobs and publishes only when something changed', () => {
    const { store } = setup()
    const listener = vi.fn()
    store.syncServerJobs([hubJob()])
    store.subscribe(listener)
    const before = store.getSnapshot()
    store.syncServerJobs([hubJob()])
    expect(listener).not.toHaveBeenCalled()
    expect(store.getSnapshot()).toBe(before)
    store.syncServerJobs([hubJob({ state: 'paused', updated_at_ms: 2_000 })])
    expect(listener).toHaveBeenCalledTimes(1)
    expect(store.getSnapshot()[0]).toMatchObject({ status: 'paused', canResume: true, canPause: false })
  })

  it('drops hub jobs the hub no longer lists and leaves local jobs alone', () => {
    const { store } = setup()
    const local = store.create(localInit, { cancel: vi.fn() })
    store.syncServerJobs([hubJob({ id: 'a' }), hubJob({ id: 'b' })])
    store.syncServerJobs([hubJob({ id: 'b' })])
    expect(store.getSnapshot().map((j) => j.id)).toEqual(['srv-b', local])
    store.syncServerJobs([])
    expect(store.getSnapshot().map((j) => j.id)).toEqual([local])
    expect(store.getSnapshot()[0]?.status).toBe('queued')
  })

  it('feeds the bytes into the speed and the time left', () => {
    const { store, tick } = setup()
    store.syncServerJobs([hubJob({ bytes_total: 10_000, bytes_done: 0 })])
    tick(1000)
    store.syncServerJobs([hubJob({ bytes_total: 10_000, bytes_done: 1000, updated_at_ms: 2 })])
    expect(store.getSnapshot()[0]).toMatchObject({ speedBps: 1000, etaSeconds: 9 })
    tick(1000)
    store.syncServerJobs([hubJob({ bytes_total: 10_000, bytes_done: 3000, updated_at_ms: 3 })])
    expect(store.getSnapshot()[0]?.speedBps).toBeCloseTo(1300)
  })

  it('lets the speed fall when the bytes stand still, and clears it when the job stops', () => {
    const { store, tick } = setup()
    store.syncServerJobs([hubJob({ bytes_total: 10_000 })])
    tick(1000)
    store.syncServerJobs([hubJob({ bytes_total: 10_000, bytes_done: 1000, updated_at_ms: 2 })])
    tick(1000)
    store.syncServerJobs([hubJob({ bytes_total: 10_000, bytes_done: 1000, updated_at_ms: 3 })])
    expect(store.getSnapshot()[0]?.speedBps).toBeCloseTo(700)
    store.syncServerJobs([hubJob({ state: 'waiting_node', waiting_for: 'node-b', bytes_total: 10_000, bytes_done: 1000, updated_at_ms: 4 })])
    expect(store.getSnapshot()[0]).toMatchObject({ status: 'waiting_node', waitingFor: 'node-b', speedBps: null, etaSeconds: null })
  })

  it('shows the verification, notes and errors from the hub', () => {
    const { store } = setup()
    store.syncServerJobs([
      hubJob({
        kind: 'move',
        state: 'done',
        files_done: 1,
        finished_at_ms: 9_000,
        items: [hubItem({ status: 'done', source_kept: { code: 'read_only_path', message: 'x' }, left_out: 2 })],
      }),
    ])
    expect(store.getSnapshot()[0]).toMatchObject({
      status: 'done',
      verification: 'verified',
      finishedAt: 9_000,
      notes: ['Kept “a.txt” on node-a: it is read-only there.', "2 links or special files weren't copied."],
    })
    store.syncServerJobs([hubJob({ id: 'm', state: 'failed', items: [hubItem({ status: 'failed', error: { code: 'hash_mismatch', message: 'node-b received a different copy of a.txt than node-a sent; the bad copy was discarded' } })] })])
    expect(store.getSnapshot()[0]).toMatchObject({ status: 'failed', verification: 'mismatch', canRetry: true })
    expect(store.getSnapshot()[0]?.error).toMatch(/different copy/)
  })

  it("doesn't touch local jobs when syncing", () => {
    const { store } = setup()
    const id = store.create(localInit, { cancel: vi.fn() })
    store.update(id, { status: 'running', bytesDone: 5 })
    const before = store.getSnapshot()[0]
    store.syncServerJobs([hubJob()])
    expect(store.getSnapshot().find((j) => j.id === id)).toBe(before)
  })
})

describe('hub job controls', () => {
  const syncOne = (over = {}) => {
    const s = setup()
    s.store.syncServerJobs([hubJob({ id: 'j1', ...over })])
    return s
  }

  it('pause calls the hub and refreshes', async () => {
    const { store } = syncOne()
    store.pause('srv-j1')
    expect(mocked.pauseTransfer).toHaveBeenCalledWith('j1')
    await flush()
    expect(mocked.refreshServerJobs).toHaveBeenCalled()
    // The status follows the hub, not the click.
    expect(store.getSnapshot()[0]?.status).toBe('running')
  })

  it('resume only works on a paused job', () => {
    const { store } = syncOne()
    store.resume('srv-j1')
    expect(mocked.resumeTransfer).not.toHaveBeenCalled()
    store.syncServerJobs([hubJob({ id: 'j1', state: 'paused', updated_at_ms: 2 })])
    store.resume('srv-j1')
    expect(mocked.resumeTransfer).toHaveBeenCalledWith('j1')
    store.pause('srv-j1') // paused jobs can't pause again
    expect(mocked.pauseTransfer).not.toHaveBeenCalled()
  })

  it('cancel and retry call the hub and leave the status to the hub', () => {
    const { store } = syncOne()
    store.cancel('srv-j1')
    expect(mocked.cancelTransfer).toHaveBeenCalledWith('j1')
    expect(store.getSnapshot()[0]?.status).toBe('running')
    store.syncServerJobs([hubJob({ id: 'j1', state: 'failed', updated_at_ms: 2 })])
    store.retry('srv-j1')
    expect(mocked.retryTransfer).toHaveBeenCalledWith('j1')
    expect(store.getSnapshot()[0]?.status).toBe('failed')
  })

  it('shows what went wrong when the hub refuses', async () => {
    const { store } = syncOne()
    mocked.pauseTransfer.mockRejectedValueOnce(new ApiError('conflict', 409, 'That transfer already finished.'))
    store.pause('srv-j1')
    await flush()
    expect(store.getSnapshot()[0]?.error).toBe('That transfer already finished.')
    // The same poll answer doesn't wipe it; a change on the hub does.
    store.syncServerJobs([hubJob({ id: 'j1' })])
    expect(store.getSnapshot()[0]?.error).toBe('That transfer already finished.')
    store.syncServerJobs([hubJob({ id: 'j1', state: 'done', updated_at_ms: 3 })])
    expect(store.getSnapshot()[0]?.error).toBeNull()
  })

  it('removing a finished hub job deletes it on the hub, and a poll in between does not bring it back', async () => {
    const { store } = syncOne({ state: 'done' })
    store.remove('srv-j1')
    expect(mocked.deleteTransfer).toHaveBeenCalledWith('j1')
    expect(store.getSnapshot()).toEqual([])
    store.syncServerJobs([hubJob({ id: 'j1', state: 'done' })])
    expect(store.getSnapshot()).toEqual([])
    await flush()
    expect(mocked.refreshServerJobs).toHaveBeenCalled()
    store.syncServerJobs([])
    store.syncServerJobs([hubJob({ id: 'j1', state: 'done' })]) // a new job with a recycled id would show
    expect(store.getSnapshot()).toHaveLength(1)
  })

  it('a failed delete brings the job back with the next poll', async () => {
    const { store } = syncOne({ state: 'done' })
    mocked.deleteTransfer.mockRejectedValueOnce(new ApiError('internal', 500, 'boom'))
    store.remove('srv-j1')
    await flush()
    store.syncServerJobs([hubJob({ id: 'j1', state: 'done' })])
    expect(store.getSnapshot()).toHaveLength(1)
  })

  it("won't dismiss a hub job that is still going", () => {
    const { store } = syncOne()
    store.remove('srv-j1')
    expect(mocked.deleteTransfer).not.toHaveBeenCalled()
    expect(store.getSnapshot()).toHaveLength(1)
  })

  it('clearFinished also clears the hub when hub jobs are among the finished', async () => {
    const { store } = setup()
    const local = store.create(localInit, { cancel: vi.fn() })
    store.finish(local, 'done')
    store.syncServerJobs([hubJob({ id: 'a', state: 'done' }), hubJob({ id: 'b', state: 'cancelled' }), hubJob({ id: 'c' })])
    store.clearFinished()
    expect(store.getSnapshot().map((j) => j.id)).toEqual(['srv-c'])
    expect(mocked.clearTransfers).toHaveBeenCalledTimes(1)
    await flush()
    expect(mocked.refreshServerJobs).toHaveBeenCalled()
  })

  it('clearFinished leaves the hub alone when only local jobs finished', () => {
    const { store } = setup()
    const local = store.create(localInit, { cancel: vi.fn() })
    store.finish(local, 'done')
    store.syncServerJobs([hubJob()])
    store.clearFinished()
    expect(mocked.clearTransfers).not.toHaveBeenCalled()
  })
})
