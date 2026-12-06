/**
 * The thumbnail loader. The app shares a handful of HTTP/1.1 connections, so thumbnail
 * requests wait in a queue and at most `maxConcurrent` run at once. The newest request goes
 * first (what the user scrolled to last is what they're looking at), a request nobody wants
 * any more is dropped or aborted, and finished thumbnails live in a small LRU of object URLs
 * that are revoked when they fall out of it. The fetches use the browser's normal HTTP cache,
 * so the hub's immutable responses come back without a network trip.
 */

export interface ThumbQueueOptions {
  maxConcurrent?: number
  maxCached?: number
  fetchImpl?: typeof fetch
  createObjectURL?: (blob: Blob) => string
  revokeObjectURL?: (url: string) => void
}

export type ThumbResult = { url: string } | { failed: true }

interface Job {
  url: string
  controller: AbortController | null
  subscribers: Set<(r: ThumbResult) => void>
}

export class ThumbQueue {
  private readonly maxConcurrent: number
  private readonly maxCached: number
  private readonly fetchImpl: typeof fetch
  private readonly create: (blob: Blob) => string
  private readonly revoke: (url: string) => void
  /** Source URL -> object URL, oldest first (Map keeps insertion order; touching re-inserts). */
  private readonly cache = new Map<string, string>()
  private readonly failed = new Set<string>()
  private readonly jobs = new Map<string, Job>()
  /** Jobs waiting for a slot; the last one is the newest. */
  private pending: Job[] = []
  private running = 0
  /** Subscribers that keep a cached thumbnail alive (it's on screen), by source URL. */
  private readonly holders = new Map<string, number>()

  constructor(opts: ThumbQueueOptions = {}) {
    this.maxConcurrent = opts.maxConcurrent ?? 4
    this.maxCached = opts.maxCached ?? 300
    this.fetchImpl = opts.fetchImpl ?? ((...args) => fetch(...args))
    this.create = opts.createObjectURL ?? ((blob) => URL.createObjectURL(blob))
    this.revoke = opts.revokeObjectURL ?? ((url) => URL.revokeObjectURL(url))
  }

  /** A thumbnail already in memory, marked as recently used. */
  peek(url: string): string | undefined {
    const hit = this.cache.get(url)
    if (hit !== undefined) {
      this.cache.delete(url)
      this.cache.set(url, hit)
    }
    return hit
  }

  hasFailed(url: string): boolean {
    return this.failed.has(url)
  }

  /**
   * Asks for a thumbnail. `onResult` is called once it's ready or has failed (immediately, from
   * memory, if it is already there). The returned function cancels the request and lets go of the
   * thumbnail; call it when the tile goes away.
   */
  request(url: string, onResult: (r: ThumbResult) => void): () => void {
    this.holders.set(url, (this.holders.get(url) ?? 0) + 1)
    let released = false
    const release = () => {
      if (released) return
      released = true
      const left = (this.holders.get(url) ?? 1) - 1
      if (left <= 0) this.holders.delete(url)
      else this.holders.set(url, left)
      this.evict()
    }

    const cached = this.peek(url)
    if (cached !== undefined) {
      onResult({ url: cached })
      return release
    }
    if (this.failed.has(url)) {
      onResult({ failed: true })
      return release
    }

    let job = this.jobs.get(url)
    if (!job) {
      job = { url, controller: null, subscribers: new Set() }
      this.jobs.set(url, job)
      this.pending.push(job)
    }
    job.subscribers.add(onResult)
    this.pump()

    return () => {
      const j = this.jobs.get(url)
      if (j) {
        j.subscribers.delete(onResult)
        if (j.subscribers.size === 0) this.drop(j)
      }
      release()
    }
  }

  /** How many thumbnails are held in memory (tests). */
  get cachedCount(): number {
    return this.cache.size
  }

  get inFlight(): number {
    return this.running
  }

  get queued(): number {
    return this.pending.length
  }

  /** Revokes everything (tests, sign-out). */
  clear(): void {
    for (const job of [...this.jobs.values()]) this.drop(job)
    for (const obj of this.cache.values()) this.revoke(obj)
    this.cache.clear()
    this.failed.clear()
    this.holders.clear()
  }

  private drop(job: Job) {
    this.jobs.delete(job.url)
    const at = this.pending.indexOf(job)
    if (at >= 0) this.pending.splice(at, 1)
    job.controller?.abort()
  }

  private pump() {
    while (this.running < this.maxConcurrent) {
      const job = this.pending.pop()
      if (!job) return
      this.running++
      const controller = new AbortController()
      job.controller = controller
      void this.run(job, controller).finally(() => {
        this.running--
        this.pump()
      })
    }
  }

  private async run(job: Job, controller: AbortController) {
    let result: ThumbResult
    let transient = true // a network error is worth another try later
    try {
      const res = await this.fetchImpl(job.url, { signal: controller.signal, credentials: 'same-origin' })
      // An offline node or a busy hub may be fine in a minute, so those aren't remembered as failures.
      transient = res.status === 503 || res.status === 429
      if (!res.ok) throw new Error(`HTTP ${res.status}`)
      const blob = await res.blob()
      if (controller.signal.aborted) return
      if (blob.type && !blob.type.startsWith('image/')) throw new Error('not an image')
      const obj = this.create(blob)
      this.cache.set(job.url, obj)
      result = { url: obj }
    } catch {
      if (controller.signal.aborted) return
      if (!transient) this.failed.add(job.url)
      result = { failed: true }
    }
    // A job that was cancelled while its fetch finished was already removed from `jobs`.
    if (this.jobs.get(job.url) === job) this.jobs.delete(job.url)
    for (const cb of job.subscribers) cb(result)
    this.evict()
  }

  /** Drops the least recently used thumbnails nobody is showing until the cache fits. */
  private evict() {
    if (this.cache.size <= this.maxCached) return
    for (const [src, obj] of this.cache) {
      if (this.cache.size <= this.maxCached) break
      if (this.holders.has(src)) continue
      this.cache.delete(src)
      this.revoke(obj)
    }
  }
}

/** The app-wide queue. */
export const thumbQueue = new ThumbQueue()
