import { describe, expect, it, vi } from 'vitest'
import { createTransferStore } from './jobs'
import type { JobControls, JobInit } from './types'

function setup() {
  let t = 1_000_000
  const store = createTransferStore({ now: () => t })
  const tick = (ms: number) => {
    t += ms
  }
  return { store, tick }
}

const init = (over: Partial<JobInit> = {}): JobInit => ({
  kind: 'upload',
  title: 'Uploading 2 files to photos',
  node: 'node-a',
  destDir: '/srv/data/photos',
  bytesTotal: 1000,
  itemsTotal: 2,
  ...over,
})

const controls = (over: Partial<JobControls> = {}): JobControls => ({ cancel: vi.fn(), ...over })

describe('createTransferStore', () => {
  it('creates queued jobs, newest first, with stable snapshots', () => {
    const { store } = setup()
    const a = store.create(init({ title: 'a' }), controls())
    const first = store.getSnapshot()
    expect(store.getSnapshot()).toBe(first)
    const b = store.create(init({ title: 'b' }), controls())
    const jobs = store.getSnapshot()
    expect(jobs).not.toBe(first)
    expect(jobs.map((j) => j.id)).toEqual([b, a])
    expect(jobs[0]).toMatchObject({ status: 'queued', destNode: 'node-a', bytesDone: 0, canRetry: false, speedBps: null })
  })

  it('notifies subscribers, and not after unsubscribing', () => {
    const { store } = setup()
    const listener = vi.fn()
    const off = store.subscribe(listener)
    const id = store.create(init(), controls())
    store.update(id, { status: 'running' })
    expect(listener).toHaveBeenCalledTimes(2)
    off()
    store.update(id, { currentItem: 'a.txt' })
    expect(listener).toHaveBeenCalledTimes(2)
  })

  it('smooths speed and derives the time left', () => {
    const { store, tick } = setup()
    const id = store.create(init({ bytesTotal: 10_000 }), controls())
    store.update(id, { status: 'running' })
    tick(1000)
    store.update(id, { bytesDone: 1000 }) // 1000 B/s
    expect(store.getSnapshot()[0]).toMatchObject({ speedBps: 1000, etaSeconds: 9 })
    tick(1000)
    store.update(id, { bytesDone: 3000 }) // 2000 B/s now: 0.3 * 2000 + 0.7 * 1000 = 1300
    const job = store.getSnapshot()[0]!
    expect(job.speedBps).toBeCloseTo(1300)
    expect(job.etaSeconds).toBeCloseTo(7000 / 1300)
  })

  it('ignores byte updates that arrive too close together', () => {
    const { store, tick } = setup()
    const id = store.create(init({ bytesTotal: 10_000 }), controls())
    store.update(id, { status: 'running' })
    tick(1000)
    store.update(id, { bytesDone: 1000 })
    tick(10)
    store.update(id, { bytesDone: 1500 }) // 10 ms later: no new sample
    expect(store.getSnapshot()[0]?.speedBps).toBe(1000)
    expect(store.getSnapshot()[0]?.bytesDone).toBe(1500)
    tick(990) // 1 s since the last sample, 1000 bytes more
    store.update(id, { bytesDone: 2000 })
    expect(store.getSnapshot()[0]?.speedBps).toBeCloseTo(0.3 * 1000 + 0.7 * 1000)
  })

  it('has no speed or time left without a total, or while not running', () => {
    const { store, tick } = setup()
    const id = store.create(init({ bytesTotal: null }), controls())
    store.update(id, { status: 'running' })
    tick(1000)
    store.update(id, { bytesDone: 500 })
    expect(store.getSnapshot()[0]).toMatchObject({ speedBps: 500, etaSeconds: null })
    store.update(id, { status: 'waiting' })
    expect(store.getSnapshot()[0]).toMatchObject({ status: 'waiting', speedBps: null, etaSeconds: null })
  })

  it('does not count time spent waiting for the user as slow transfer', () => {
    const { store, tick } = setup()
    const id = store.create(init({ bytesTotal: 100_000 }), controls())
    store.update(id, { status: 'running' })
    tick(1000)
    store.update(id, { bytesDone: 1000 })
    store.update(id, { status: 'waiting' })
    tick(60_000)
    store.update(id, { status: 'running' })
    tick(1000)
    store.update(id, { bytesDone: 2000 })
    expect(store.getSnapshot()[0]?.speedBps).toBeCloseTo(1000)
  })

  it('starts measuring again when the byte count goes backwards (a file started over)', () => {
    const { store, tick } = setup()
    const id = store.create(init({ bytesTotal: 100_000 }), controls())
    store.update(id, { status: 'running' })
    tick(1000)
    store.update(id, { bytesDone: 4000 })
    tick(1000)
    store.update(id, { bytesDone: 3000 })
    expect(store.getSnapshot()[0]).toMatchObject({ speedBps: null, etaSeconds: null })
    tick(1000)
    store.update(id, { bytesDone: 4000 })
    expect(store.getSnapshot()[0]?.speedBps).toBeGreaterThan(0)
  })

  it('finishes jobs once, and ignores later updates', () => {
    const { store, tick } = setup()
    const id = store.create(init(), controls())
    store.update(id, { status: 'running', currentItem: 'a.txt' })
    tick(5)
    store.finish(id, 'failed', 'The disk is full.')
    expect(store.getSnapshot()[0]).toMatchObject({ status: 'failed', error: 'The disk is full.', currentItem: null, finishedAt: 1_000_005, canRetry: false })
    store.finish(id, 'done')
    store.update(id, { bytesDone: 5 })
    expect(store.getSnapshot()[0]).toMatchObject({ status: 'failed', bytesDone: 0 })
  })

  it('cancels through the job controls', () => {
    const { store } = setup()
    const c = controls()
    const id = store.create(init(), c)
    store.update(id, { status: 'running' })
    store.cancel(id)
    expect(c.cancel).toHaveBeenCalledTimes(1)
    expect(store.getSnapshot()[0]?.status).toBe('cancelled')
    store.cancel(id) // already finished
    expect(c.cancel).toHaveBeenCalledTimes(1)
  })

  it('retries failed and cancelled jobs that supplied retry', () => {
    const { store } = setup()
    const retry = vi.fn()
    const id = store.create(init(), controls({ retry }))
    store.retry(id) // not finished: nothing happens
    expect(retry).not.toHaveBeenCalled()
    store.finish(id, 'failed', 'boom')
    expect(store.getSnapshot()[0]?.canRetry).toBe(true)
    store.retry(id)
    expect(retry).toHaveBeenCalledTimes(1)
    expect(store.getSnapshot()[0]).toMatchObject({ status: 'running', error: null, canRetry: false, finishedAt: null })
    store.finish(id, 'cancelled')
    expect(store.getSnapshot()[0]?.canRetry).toBe(true)
  })

  it('cannot retry a job without retry, or one that is done', () => {
    const { store } = setup()
    const a = store.create(init(), controls())
    store.finish(a, 'failed', 'x')
    expect(store.getSnapshot()[0]?.canRetry).toBe(false)
    const b = store.create(init(), controls({ retry: vi.fn() }))
    store.finish(b, 'done')
    expect(store.getSnapshot()[0]?.canRetry).toBe(false)
  })

  it('removes jobs and clears the finished ones only', () => {
    const { store } = setup()
    const running = store.create(init({ title: 'running' }), controls())
    const done = store.create(init({ title: 'done' }), controls())
    const failed = store.create(init({ title: 'failed' }), controls())
    const cancelled = store.create(init({ title: 'cancelled' }), controls())
    store.update(running, { status: 'running' })
    store.finish(done, 'done')
    store.finish(failed, 'failed', 'x')
    store.finish(cancelled, 'cancelled')
    store.remove(failed)
    expect(store.getSnapshot().map((j) => j.title)).toEqual(['cancelled', 'done', 'running'])
    const before = store.getSnapshot()
    store.clearFinished()
    expect(store.getSnapshot().map((j) => j.title)).toEqual(['running'])
    store.clearFinished()
    expect(store.getSnapshot()).not.toBe(before)
  })
})
