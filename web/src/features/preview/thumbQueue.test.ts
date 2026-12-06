import { describe, expect, it, vi } from 'vitest'
import { ThumbQueue, type ThumbResult } from './thumbQueue'

interface Pending {
  url: string
  signal: AbortSignal
  resolve: (status?: number, type?: string) => void
}

/** A fetch whose requests stay open until the test settles them, and that rejects when aborted. */
function harness(opts: { maxConcurrent?: number; maxCached?: number } = {}) {
  const pending: Pending[] = []
  const started: string[] = []
  let counter = 0
  const created: string[] = []
  const revoked: string[] = []
  const fetchImpl = vi.fn((url: RequestInfo | URL, init?: RequestInit) => {
    const u = String(url)
    started.push(u)
    return new Promise<Response>((resolve, reject) => {
      const signal = init!.signal!
      signal.addEventListener('abort', () => reject(new DOMException('aborted', 'AbortError')))
      pending.push({
        url: u,
        signal,
        resolve: (status = 200, type = 'image/webp') =>
          resolve(new Response(status === 200 ? 'x' : 'no', { status, headers: { 'content-type': status === 200 ? type : 'text/plain' } })),
      })
    })
  }) as unknown as typeof fetch
  const queue = new ThumbQueue({
    ...opts,
    fetchImpl,
    createObjectURL: () => {
      const url = `blob:t/${++counter}`
      created.push(url)
      return url
    },
    revokeObjectURL: (url) => void revoked.push(url),
  })
  const flush = () => new Promise((r) => setTimeout(r, 0))
  const settle = async (url: string, status?: number, type?: string) => {
    pending.find((p) => p.url === url && !p.signal.aborted)!.resolve(status, type)
    await flush()
  }
  return { queue, pending, started, created, revoked, settle, flush }
}

const want = (queue: ThumbQueue, url: string, results: Record<string, ThumbResult> = {}) =>
  queue.request(url, (r) => {
    results[url] = r
  })

describe('ThumbQueue', () => {
  it('runs at most four fetches at once and starts the newest request first', async () => {
    const h = harness()
    const cancels = ['a', 'b', 'c', 'd', 'e', 'f', 'g'].map((n) => want(h.queue, `/t/${n}`))
    expect(h.queue.inFlight).toBe(4)
    expect(h.queue.queued).toBe(3)
    // The first four started in LIFO order from the queue: a was alone when it was requested, so it ran
    // right away; the rest were already waiting when slots freed up.
    expect(h.started).toEqual(['/t/a', '/t/b', '/t/c', '/t/d'])

    await h.settle('/t/a')
    // Newest waiting request (g) takes the freed slot, not the oldest (e).
    expect(h.started[4]).toBe('/t/g')
    expect(h.queue.inFlight).toBe(4)
    cancels.forEach((c) => c())
  })

  it('delivers the result and serves repeat requests from memory', async () => {
    const h = harness()
    const results: Record<string, ThumbResult> = {}
    want(h.queue, '/t/a', results)
    await h.settle('/t/a')
    expect(results['/t/a']).toEqual({ url: 'blob:t/1' })

    const again: Record<string, ThumbResult> = {}
    want(h.queue, '/t/a', again)
    expect(again['/t/a']).toEqual({ url: 'blob:t/1' })
    expect(h.started).toEqual(['/t/a'])
  })

  it('shares one fetch between tiles asking for the same URL', async () => {
    const h = harness()
    const r1: Record<string, ThumbResult> = {}
    const r2: Record<string, ThumbResult> = {}
    want(h.queue, '/t/a', r1)
    want(h.queue, '/t/a', r2)
    await h.settle('/t/a')
    expect(h.started).toEqual(['/t/a'])
    expect(r1['/t/a']).toEqual(r2['/t/a'])
  })

  it('aborts a running fetch when its tile goes away, and frees the slot', async () => {
    const h = harness({ maxConcurrent: 1 })
    const cancelA = want(h.queue, '/t/a')
    want(h.queue, '/t/b')
    expect(h.started).toEqual(['/t/a'])
    cancelA()
    expect(h.pending[0]!.signal.aborted).toBe(true)
    await h.flush()
    expect(h.started).toEqual(['/t/a', '/t/b'])
    expect(h.queue.inFlight).toBe(1)
  })

  it('never starts a request that was cancelled while it waited', async () => {
    const h = harness({ maxConcurrent: 1 })
    want(h.queue, '/t/a')
    const cancelB = want(h.queue, '/t/b')
    cancelB()
    expect(h.queue.queued).toBe(0)
    await h.settle('/t/a')
    expect(h.started).toEqual(['/t/a'])
  })

  it('keeps a shared fetch alive until every tile has let go', async () => {
    const h = harness()
    const c1 = want(h.queue, '/t/a')
    const c2 = want(h.queue, '/t/a')
    c1()
    expect(h.pending[0]!.signal.aborted).toBe(false)
    c2()
    expect(h.pending[0]!.signal.aborted).toBe(true)
  })

  it('revokes the least recently used object URLs beyond the limit, but not ones on screen', async () => {
    const h = harness({ maxCached: 2 })
    const cancelA = want(h.queue, '/t/a') // stays on screen
    await h.settle('/t/a')
    const cancelB = want(h.queue, '/t/b')
    await h.settle('/t/b')
    cancelB() // off screen
    const cancelC = want(h.queue, '/t/c')
    await h.settle('/t/c')
    // Three cached, limit two: the oldest unheld one (b) goes; a is still shown.
    expect(h.revoked).toEqual(['blob:t/2'])
    expect(h.queue.peek('/t/a')).toBe('blob:t/1')
    expect(h.queue.peek('/t/b')).toBeUndefined()
    expect(h.queue.cachedCount).toBe(2)
    cancelA()
    cancelC()
  })

  it('touching a thumbnail makes it the most recently used', async () => {
    const h = harness({ maxCached: 2 })
    for (const n of ['a', 'b']) {
      const cancel = want(h.queue, `/t/${n}`)
      await h.settle(`/t/${n}`)
      cancel()
    }
    h.queue.peek('/t/a')
    const cancelC = want(h.queue, '/t/c')
    await h.settle('/t/c')
    cancelC()
    expect(h.revoked).toEqual(['blob:t/2'])
    expect(h.queue.peek('/t/a')).toBeDefined()
  })

  it('remembers real failures but retries a busy or offline hub', async () => {
    const h = harness()
    const results: Record<string, ThumbResult> = {}
    want(h.queue, '/t/bad', results)
    await h.settle('/t/bad', 501)
    expect(results['/t/bad']).toEqual({ failed: true })
    expect(h.queue.hasFailed('/t/bad')).toBe(true)
    const again: Record<string, ThumbResult> = {}
    want(h.queue, '/t/bad', again)
    expect(again['/t/bad']).toEqual({ failed: true })
    expect(h.started).toEqual(['/t/bad'])

    want(h.queue, '/t/offline', results)
    await h.settle('/t/offline', 503)
    expect(results['/t/offline']).toEqual({ failed: true })
    expect(h.queue.hasFailed('/t/offline')).toBe(false)
  })

  it('treats a non-image response as a failure', async () => {
    const h = harness()
    const results: Record<string, ThumbResult> = {}
    want(h.queue, '/t/html', results)
    await h.settle('/t/html', 200, 'text/html')
    expect(results['/t/html']).toEqual({ failed: true })
    expect(h.created).toEqual([])
  })

  it('clear() revokes everything and aborts what is running', async () => {
    const h = harness()
    want(h.queue, '/t/a')
    await h.settle('/t/a')
    want(h.queue, '/t/b')
    h.queue.clear()
    expect(h.revoked).toEqual(['blob:t/1'])
    expect(h.pending.find((p) => p.url === '/t/b')!.signal.aborted).toBe(true)
  })
})
