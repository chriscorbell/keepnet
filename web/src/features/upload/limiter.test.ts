import { describe, expect, it } from 'vitest'
import { createLimiter } from './limiter'

describe('createLimiter', () => {
  it('lets only `limit` holders in and hands slots on in order', async () => {
    const limiter = createLimiter(2)
    const a = await limiter.acquire()
    const b = await limiter.acquire()
    const order: string[] = []
    const c = limiter.acquire().then((r) => (order.push('c'), r))
    const d = limiter.acquire().then((r) => (order.push('d'), r))
    await Promise.resolve()
    expect(order).toEqual([])
    a()
    const rc = await c
    expect(order).toEqual(['c'])
    b()
    await d
    expect(order).toEqual(['c', 'd'])
    rc()
  })

  it('a release counts once', async () => {
    const limiter = createLimiter(1)
    const a = await limiter.acquire()
    a()
    a()
    await limiter.acquire()
    let got = false
    void limiter.acquire().then(() => (got = true))
    await Promise.resolve()
    expect(got).toBe(false)
  })

  it('a waiter that is aborted leaves the line', async () => {
    const limiter = createLimiter(1)
    const a = await limiter.acquire()
    const ac = new AbortController()
    const waiting = limiter.acquire(ac.signal)
    ac.abort()
    await expect(waiting).rejects.toMatchObject({ name: 'AbortError' })
    a()
    // The slot is free for the next caller, not lost to the aborted one.
    await limiter.acquire()
  })
})
