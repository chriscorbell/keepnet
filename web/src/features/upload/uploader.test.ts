import { afterEach, describe, expect, it, vi } from 'vitest'
import { ApiError } from '../../api/client'
import type { CreateUploadRequest, CreateUploadResponse, FileEntry, FinishUploadRequest, ItemResult, UploadSession } from '../../proto/generated'
import { subscribeChanges, type Change } from '../fileops/changes'
import type { ConflictChoice, ConflictInfo } from '../fileops/conflictTypes'
import { createTransferStore } from '../transfers/jobs'
import type { UploadApi } from './api'
import type { UploadItem } from './traverse'
import { startUpload } from './uploader'

const DIR = '/srv/data/photos'
const CHUNK = 4

const makeFile = (name: string, size: number) => new File([new Uint8Array(size)], name)
const item = (rel: string, size: number): UploadItem => ({ relativePath: rel, file: makeFile(rel.split('/').pop()!, size) })
const entry = (path: string): FileEntry => ({ name: path.split('/').pop()!, path, kind: 'file', category: 'other', size: 1 })

/** A hub that holds sessions in memory, with hooks to break things. */
class FakeHub implements UploadApi {
  taken = new Set<string>()
  sessions = new Map<string, UploadSession & { mode: string }>()
  opened: { rel: string; mode: string | undefined; id: string }[] = []
  puts: { id: string; offset: number; size: number }[] = []
  finished: { path: string; body: FinishUploadRequest }[] = []
  aborted: string[] = []
  /** Throws instead of the n-th (0-based) put, once. */
  failPut = new Map<number, Error>()
  /** Names that become taken between opening and finishing. */
  takenAtFinish = new Set<string>()
  aborts: AbortSignal[] = []
  private next = 0
  private putCount = 0
  /** Resolves a put when called, so tests can hold one in flight. */
  hold: ((release: () => void) => void) | null = null

  async createUpload(_node: string, body: CreateUploadRequest): Promise<CreateUploadResponse> {
    const path = `${body.dir}/${body.relative_path}`
    const mode = body.conflict ?? 'ask'
    if (this.taken.has(path) && mode !== 'replace' && mode !== 'keep_both') {
      return mode === 'skip' ? { status: 'skipped', existing: entry(path) } : { status: 'conflict', existing: entry(path) }
    }
    const id = `u${++this.next}`
    const session = { id, node: 'node-a', path, size: body.size, offset: 0, mode }
    this.sessions.set(id, session)
    this.opened.push({ rel: body.relative_path, mode: body.conflict, id })
    return { status: 'ready', session: { ...session } }
  }

  async getUpload(id: string): Promise<UploadSession> {
    const s = this.sessions.get(id)
    if (!s) throw new ApiError('not_found', 404, 'gone')
    return { ...s }
  }

  async putChunk(id: string, offset: number, body: Blob, opts?: { signal?: AbortSignal; onProgress?: (n: number) => void }): Promise<UploadSession> {
    const n = this.putCount++
    this.puts.push({ id, offset, size: body.size })
    if (opts?.signal) this.aborts.push(opts.signal)
    const fail = this.failPut.get(n)
    if (fail) {
      this.failPut.delete(n)
      // Like a dropped connection after the agent stored half the chunk's worth: nothing is confirmed.
      throw fail
    }
    if (this.hold) {
      const hold = this.hold
      await new Promise<void>((resolve, reject) => {
        hold(resolve)
        opts?.signal?.addEventListener('abort', () => reject(new DOMException('Aborted', 'AbortError')))
      })
    }
    const s = this.sessions.get(id)
    if (!s) throw new ApiError('not_found', 404, 'gone')
    if (offset !== s.offset) throw new ApiError('range_not_satisfiable', 416, 'offset')
    s.offset += body.size
    opts?.onProgress?.(body.size)
    return { ...s }
  }

  async finishUpload(id: string, body: FinishUploadRequest): Promise<ItemResult> {
    const s = this.sessions.get(id)
    if (!s) throw new ApiError('not_found', 404, 'gone')
    const mode = body.conflict ?? s.mode
    const name = s.path
    if (this.takenAtFinish.has(name) && mode === 'ask') return { source: name, status: 'conflict', existing: entry(name) }
    this.sessions.delete(id)
    if (this.takenAtFinish.has(name) && mode === 'skip') return { source: name, status: 'skipped', existing: entry(name) }
    this.finished.push({ path: name, body })
    return { source: name, status: 'done' }
  }

  /** Files that exist on the node, by path (what a stat would find). */
  onDisk = new Map<string, FileEntry>()

  async statEntry(_node: string, path: string): Promise<FileEntry> {
    const found = this.onDisk.get(path)
    if (!found) throw new ApiError('not_found', 404, 'gone')
    return found
  }

  async abortUpload(id: string): Promise<void> {
    this.aborted.push(id)
    this.sessions.delete(id)
  }
}

function setup(hub = new FakeHub(), choices: ConflictChoice[] = []) {
  const store = createTransferStore()
  const asked: ConflictInfo[] = []
  const resolveConflict = vi.fn(async (info: ConflictInfo): Promise<ConflictChoice> => {
    asked.push(info)
    return choices.shift() ?? { mode: 'cancel' }
  })
  const run = (items: UploadItem[], extra: Partial<Parameters<typeof startUpload>[0]> = {}) =>
    startUpload({
      node: 'node-a',
      dir: DIR,
      items,
      store,
      resolveConflict,
      api: hub,
      sleep: async () => undefined,
      chunkBytes: CHUNK,
      ...extra,
    })
  return { hub, store, asked, resolveConflict, run, job: () => store.getSnapshot()[0]! }
}

const unsubscribe: (() => void)[] = []
afterEach(() => {
  while (unsubscribe.length) unsubscribe.pop()?.()
})

describe('startUpload', () => {
  it('uploads files in chunks and finishes the job', async () => {
    const { hub, run, job } = setup()
    const h = run([item('a.bin', 10), item('docs/b.bin', 4)])
    await h.whenIdle()
    expect(hub.puts.filter((p) => p.id === 'u1')).toEqual([
      { id: 'u1', offset: 0, size: 4 },
      { id: 'u1', offset: 4, size: 4 },
      { id: 'u1', offset: 8, size: 2 },
    ])
    expect(hub.puts.filter((p) => p.id === 'u2')).toEqual([{ id: 'u2', offset: 0, size: 4 }])
    expect(hub.opened.map((o) => o.rel)).toEqual(['a.bin', 'docs/b.bin'])
    expect(hub.finished.map((f) => f.path).sort()).toEqual([`${DIR}/a.bin`, `${DIR}/docs/b.bin`])
    expect(job()).toMatchObject({
      kind: 'upload',
      title: 'Uploaded 2 files to photos',
      status: 'done',
      bytesDone: 14,
      bytesTotal: 14,
      itemsDone: 2,
      itemsTotal: 2,
      itemsFailed: 0,
      itemsSkipped: 0,
    })
  })

  it('uses the file name in the title of a single file, and the node name for the root', async () => {
    const { store, run } = setup()
    const h = run([item('a.bin', 1)], { dir: '/' })
    expect(store.getSnapshot()[0]?.title).toBe('Uploading a.bin to node-a')
    await h.whenIdle()
  })

  it('creates no job for nothing', () => {
    const { store, run } = setup()
    expect(run([]).jobId).toBe('')
    expect(store.getSnapshot()).toEqual([])
  })

  it('uploads an empty file with no chunk', async () => {
    const { hub, run, job } = setup()
    await run([item('empty.txt', 0)]).whenIdle()
    expect(hub.puts).toEqual([])
    expect(hub.finished).toHaveLength(1)
    expect(job()).toMatchObject({ status: 'done', itemsDone: 1, bytesTotal: 0 })
  })

  it('never has more than three files in flight', async () => {
    const hub = new FakeHub()
    let inFlight = 0
    let peak = 0
    const releases: (() => void)[] = []
    hub.hold = (release) => {
      inFlight++
      peak = Math.max(peak, inFlight)
      releases.push(() => {
        inFlight--
        release()
      })
    }
    const { run } = setup(hub)
    const h = run(Array.from({ length: 7 }, (_, i) => item(`f${i}.bin`, 3)))
    for (let i = 0; i < 50 && hub.finished.length < 7; i++) {
      await new Promise((r) => setTimeout(r, 0))
      releases.splice(0).forEach((r) => r())
    }
    await h.whenIdle()
    expect(peak).toBe(3)
    expect(hub.finished).toHaveLength(7)
  })

  it('resumes a failed chunk from the offset the agent confirmed', async () => {
    const hub = new FakeHub()
    hub.failPut.set(1, new ApiError('network', 0, 'Could not reach the hub.')) // second chunk
    const { run, job } = setup(hub)
    await run([item('a.bin', 10)]).whenIdle()
    expect(hub.puts.map((p) => p.offset)).toEqual([0, 4, 4, 8])
    expect(hub.finished).toHaveLength(1)
    expect(job()).toMatchObject({ status: 'done', bytesDone: 10 })
  })

  it('resumes from the agent offset even when the failed chunk had actually landed', async () => {
    const hub = new FakeHub()
    const put = hub.putChunk.bind(hub)
    let calls = 0
    hub.putChunk = async (id, offset, body, opts) => {
      const s = await put(id, offset, body, opts)
      if (++calls === 1) throw new ApiError('internal', 502, 'bad gateway') // stored, but the reply was lost
      return s
    }
    const { run } = setup(hub)
    await run([item('a.bin', 10)]).whenIdle()
    expect(hub.puts.map((p) => p.offset)).toEqual([0, 4, 8])
    expect(hub.finished).toHaveLength(1)
  })

  it('treats 416 as "ask the agent where it is"', async () => {
    const hub = new FakeHub()
    hub.failPut.set(0, new ApiError('range_not_satisfiable', 416, 'offset'))
    const { run } = setup(hub)
    await run([item('a.bin', 6)]).whenIdle()
    expect(hub.puts.map((p) => p.offset)).toEqual([0, 0, 4])
    expect(hub.finished).toHaveLength(1)
  })

  it('gives up on a chunk after five tries and fails the job with a plain sentence', async () => {
    const hub = new FakeHub()
    for (let i = 0; i < 10; i++) hub.failPut.set(i, new ApiError('internal', 500, 'oops'))
    const { run, job, hub: h } = setup(hub)
    await run([item('a.bin', 6)]).whenIdle()
    expect(h.puts).toHaveLength(5)
    expect(job()).toMatchObject({ status: 'failed', itemsFailed: 1, itemsDone: 0, canRetry: true, error: 'oops' })
  })

  it('stops the job when the hub or node cannot be reached, and retry picks up where it was', async () => {
    const hub = new FakeHub()
    for (let i = 0; i < 5; i++) hub.failPut.set(i, new ApiError('node_offline', 503, 'down'))
    const { run, job, store } = setup(hub)
    const h = run(
      Array.from({ length: 6 }, (_, i) => item(`f${i}.bin`, 6)),
      { concurrency: 1 },
    )
    await h.whenIdle()
    expect(job()).toMatchObject({ status: 'failed', error: 'That node is offline.', itemsFailed: 1, itemsDone: 0 })
    expect(hub.opened).toHaveLength(1) // The other five were never started.
    store.retry(job().id)
    await h.whenIdle()
    expect(job()).toMatchObject({ status: 'done', itemsDone: 6, itemsFailed: 0 })
    expect(hub.opened).toHaveLength(6) // f0 reused its open session, the rest opened now
    expect(hub.finished).toHaveLength(6)
  })

  it('counts failed files, keeps the first error, and deletes the failed file’s session', async () => {
    const hub = new FakeHub()
    hub.failPut.set(0, new ApiError('no_space', 507, 'full'))
    const { run, job } = setup(hub)
    await run([item('a.bin', 6), item('b.bin', 2)], { concurrency: 1 }).whenIdle()
    expect(job()).toMatchObject({ status: 'failed', itemsDone: 1, itemsFailed: 1, error: 'The disk is full.' })
    expect(hub.aborted).toEqual(['u1'])
    expect(hub.finished.map((f) => f.path)).toEqual([`${DIR}/b.bin`])
  })

  it('asks on a conflict and re-creates the upload with keep_both for every file (apply to all)', async () => {
    const hub = new FakeHub()
    hub.taken.add(`${DIR}/a.txt`).add(`${DIR}/b.txt`).add(`${DIR}/c.txt`)
    const { run, asked, resolveConflict, job } = setup(hub, [{ mode: 'keep_both', applyToAll: true }])
    await run([item('a.txt', 3), item('b.txt', 3), item('c.txt', 3), item('d.txt', 3)], { concurrency: 3 }).whenIdle()
    expect(resolveConflict).toHaveBeenCalledTimes(1)
    expect(asked[0]).toMatchObject({ operation: 'upload', node: 'node-a', destDir: DIR, name: 'a.txt', incoming: { name: 'a.txt', kind: 'file', size: 3 } })
    expect(hub.finished).toHaveLength(4)
    const modes = Object.fromEntries(hub.opened.map((o) => [o.rel, o.mode]))
    expect(modes['a.txt']).toBe('keep_both')
    expect(job()).toMatchObject({ status: 'done', itemsDone: 4, itemsFailed: 0 })
  })

  it('asks once per conflict without apply to all', async () => {
    const hub = new FakeHub()
    hub.taken.add(`${DIR}/a.txt`).add(`${DIR}/b.txt`)
    const { run, asked, job } = setup(hub, [
      { mode: 'replace', applyToAll: false },
      { mode: 'keep_both', applyToAll: false },
    ])
    await run([item('a.txt', 3), item('b.txt', 3)], { concurrency: 2 }).whenIdle()
    expect(asked.map((a) => a.name)).toEqual(['a.txt', 'b.txt'])
    expect(hub.opened.map((o) => [o.rel, o.mode])).toEqual([
      ['a.txt', 'replace'],
      ['b.txt', 'keep_both'],
    ])
    expect(job().status).toBe('done')
  })

  it('shows the job as waiting while the dialog is open', async () => {
    const hub = new FakeHub()
    hub.taken.add(`${DIR}/a.txt`)
    const { store, run } = setup(hub)
    let answer: (c: ConflictChoice) => void = () => undefined
    const statuses: string[] = []
    store.subscribe(() => statuses.push(store.getSnapshot()[0]!.status))
    const h = run([item('a.txt', 3)], {
      resolveConflict: () => new Promise((resolve) => (answer = resolve)),
    })
    await vi.waitFor(() => expect(store.getSnapshot()[0]?.status).toBe('waiting'))
    answer({ mode: 'skip', applyToAll: false })
    await h.whenIdle()
    expect(statuses).toContain('waiting')
    expect(store.getSnapshot()[0]).toMatchObject({ status: 'done', itemsSkipped: 1, itemsDone: 1, bytesDone: 3 })
    expect(hub.puts).toEqual([])
  })

  it('skips files the user chose to skip, without sending bytes', async () => {
    const hub = new FakeHub()
    hub.taken.add(`${DIR}/a.txt`)
    const { run, job } = setup(hub, [{ mode: 'skip', applyToAll: true }])
    await run([item('a.txt', 3), item('b.txt', 3)], { concurrency: 1 }).whenIdle()
    expect(hub.finished.map((f) => f.path)).toEqual([`${DIR}/b.txt`])
    expect(job()).toMatchObject({ status: 'done', itemsDone: 2, itemsSkipped: 1, bytesDone: 6 })
  })

  it('uses the remembered skip for later files without a round trip that can conflict', async () => {
    const hub = new FakeHub()
    hub.taken.add(`${DIR}/a.txt`).add(`${DIR}/b.txt`)
    const { run, resolveConflict, job } = setup(hub, [{ mode: 'skip', applyToAll: true }])
    await run([item('a.txt', 3), item('b.txt', 3)], { concurrency: 1 }).whenIdle()
    expect(resolveConflict).toHaveBeenCalledTimes(1)
    expect(job()).toMatchObject({ status: 'done', itemsSkipped: 2 })
  })

  it('cancels the whole job when the dialog is cancelled, and removes open sessions', async () => {
    const hub = new FakeHub()
    hub.taken.add(`${DIR}/b.txt`)
    const { run, job } = setup(hub, [{ mode: 'cancel' }])
    const h = run([item('a.txt', 3), item('b.txt', 3), item('c.txt', 3)], { concurrency: 1 })
    await h.whenIdle()
    expect(job().status).toBe('cancelled')
    expect(hub.sessions.size).toBe(0)
    expect(hub.finished.map((f) => f.path)).toEqual([`${DIR}/a.txt`]) // Done files stay.
    expect(hub.opened.map((o) => o.rel)).toEqual(['a.txt']) // c.txt never started
  })

  it('asks again when the name was taken while the bytes were on their way', async () => {
    const hub = new FakeHub()
    hub.takenAtFinish.add(`${DIR}/a.txt`)
    const { run, asked, job } = setup(hub, [{ mode: 'keep_both', applyToAll: false }])
    await run([item('a.txt', 3)]).whenIdle()
    expect(asked).toHaveLength(1)
    expect(hub.finished).toEqual([{ path: `${DIR}/a.txt`, body: { conflict: 'keep_both' } }])
    expect(job().status).toBe('done')
  })

  it('cancel aborts in-flight requests and deletes the open sessions', async () => {
    const hub = new FakeHub()
    hub.hold = () => undefined // Every put hangs until aborted.
    const { run, store, job } = setup(hub)
    const h = run([item('a.bin', 8), item('b.bin', 8)])
    await vi.waitFor(() => expect(hub.puts).toHaveLength(2))
    store.cancel(job().id)
    await h.whenIdle()
    expect(hub.aborts.every((s) => s.aborted)).toBe(true)
    expect(hub.aborted.sort()).toEqual(['u1', 'u2'])
    expect(hub.sessions.size).toBe(0)
    expect(job()).toMatchObject({ status: 'cancelled', bytesDone: 0, canRetry: true })
  })

  it('retries a cancelled job from scratch (its sessions are gone)', async () => {
    const hub = new FakeHub()
    hub.hold = () => undefined
    const { run, store, job } = setup(hub)
    const h = run([item('a.bin', 8)])
    await vi.waitFor(() => expect(hub.puts).toHaveLength(1))
    store.cancel(job().id)
    await h.whenIdle()
    hub.hold = null
    store.retry(job().id)
    await h.whenIdle()
    expect(job()).toMatchObject({ status: 'done', itemsDone: 1, bytesDone: 8 })
    expect(hub.opened).toHaveLength(2)
  })

  it('resumes a session that still exists when retrying', async () => {
    const hub = new FakeHub()
    // Chunk 2 fails for good (a 5xx on every try), after chunk 1 landed.
    for (let i = 1; i <= 5; i++) hub.failPut.set(i, new ApiError('internal', 500, 'oops'))
    const { run, store, job } = setup(hub)
    const h = run([item('a.bin', 8)])
    await h.whenIdle()
    expect(job().status).toBe('failed')
    expect(hub.aborted).toEqual([]) // A transient failure keeps the session.
    store.retry(job().id)
    await h.whenIdle()
    expect(job().status).toBe('done')
    expect(hub.opened).toHaveLength(1)
    expect(hub.puts.at(-1)).toEqual({ id: 'u1', offset: 4, size: 4 })
  })

  it('tells open folder views what changed', async () => {
    const changes: Change[] = []
    unsubscribe.push(subscribeChanges((c) => changes.push(c)))
    const { run } = setup()
    await run([item('a.bin', 2), item('sub/deep/b.bin', 2)]).whenIdle()
    const dirs = changes.filter((c) => c.kind === 'folder').map((c) => c.dir)
    expect(new Set(dirs)).toEqual(new Set([DIR, `${DIR}/sub/deep`]))
    expect(dirs.at(-1) === DIR || dirs.includes(DIR)).toBe(true)
    expect(changes.every((c) => c.kind === 'folder' && c.node === 'node-a')).toBe(true)
  })

  it('throttles folder change events', async () => {
    const changes: Change[] = []
    unsubscribe.push(subscribeChanges((c) => changes.push(c)))
    const { run } = setup()
    await run(Array.from({ length: 30 }, (_, i) => item(`f${i}.bin`, 1))).whenIdle()
    expect(changes.length).toBeLessThan(5)
  })

  it('counts a file as uploaded when a repeated finish finds it already on the node', async () => {
    const hub = new FakeHub()
    const finish = hub.finishUpload.bind(hub)
    let calls = 0
    hub.finishUpload = async (id, body) => {
      const n = ++calls
      const r = await finish(id, body)
      // The first finish worked, but its answer never arrived.
      if (n === 1) throw new ApiError('network', 0, 'Could not reach the hub.')
      return r
    }
    hub.onDisk.set(`${DIR}/a.bin`, { ...entry(`${DIR}/a.bin`), size: 6 })
    const { run, job } = setup(hub)
    await run([item('a.bin', 6)]).whenIdle()
    expect(calls).toBe(2)
    expect(hub.aborted).toEqual([])
    expect(job()).toMatchObject({ status: 'done', itemsDone: 1, itemsFailed: 0 })
  })

  it('still fails the file when the repeated finish finds nothing of that size', async () => {
    const hub = new FakeHub()
    const finish = hub.finishUpload.bind(hub)
    let calls = 0
    hub.finishUpload = async (id, body) => {
      const n = ++calls
      const r = await finish(id, body)
      if (n === 1) throw new ApiError('network', 0, 'Could not reach the hub.')
      return r
    }
    hub.onDisk.set(`${DIR}/a.bin`, { ...entry(`${DIR}/a.bin`), size: 99 }) // somebody else's file
    const { run, job } = setup(hub)
    await run([item('a.bin', 6)]).whenIdle()
    expect(job()).toMatchObject({ status: 'failed', itemsFailed: 1, itemsDone: 0 })
  })

  it('does not look at the node when the very first finish says not found', async () => {
    const hub = new FakeHub()
    hub.finishUpload = async () => {
      throw new ApiError('not_found', 404, 'gone')
    }
    hub.onDisk.set(`${DIR}/a.bin`, { ...entry(`${DIR}/a.bin`), size: 6 })
    const { run, job } = setup(hub)
    await run([item('a.bin', 6)]).whenIdle()
    expect(job().status).toBe('failed')
  })

  it('a retry right after a cancel is not overridden by the old run winding down', async () => {
    const hub = new FakeHub()
    hub.hold = () => undefined
    const { run, store, job } = setup(hub)
    const h = run([item('a.bin', 8)])
    await vi.waitFor(() => expect(hub.puts).toHaveLength(1))
    store.cancel(job().id)
    hub.hold = null
    store.retry(job().id) // Before the cancelled run has finished its clean-up.
    expect(job().status).toBe('running')
    await h.whenIdle()
    expect(job()).toMatchObject({ status: 'done', itemsDone: 1, bytesDone: 8 })
  })

  it('withdraws its conflict dialog when the job is cancelled, and ignores a late answer', async () => {
    const hub = new FakeHub()
    hub.taken.add(`${DIR}/a.txt`)
    hub.taken.add(`${DIR}/b.txt`)
    const { store, run, job } = setup(hub)
    const signals: (AbortSignal | undefined)[] = []
    const answers: ((c: ConflictChoice) => void)[] = []
    const h = run([item('a.txt', 3)], {
      resolveConflict: (_info, signal) => {
        signals.push(signal)
        return new Promise((resolve) => answers.push(resolve))
      },
    })
    await vi.waitFor(() => expect(store.getSnapshot()[0]?.status).toBe('waiting'))
    store.cancel(job().id)
    expect(signals[0]?.aborted).toBe(true)
    // The stale dialog answered "replace for all" after the cancel: the retry must still ask.
    answers[0]!({ mode: 'replace', applyToAll: true })
    await h.whenIdle()
    store.retry(job().id)
    await vi.waitFor(() => expect(signals).toHaveLength(2))
    expect(signals[1]?.aborted).toBe(false)
    answers[1]!({ mode: 'skip', applyToAll: false })
    await h.whenIdle()
    expect(job()).toMatchObject({ status: 'done', itemsSkipped: 1 })
  })

  it('a cancel during the wind-down cancels the retry queued behind it', async () => {
    const hub = new FakeHub()
    hub.hold = () => undefined
    const { run, store, job } = setup(hub)
    const h = run([item('a.bin', 8)])
    await vi.waitFor(() => expect(hub.puts).toHaveLength(1))
    store.cancel(job().id)
    store.retry(job().id)
    store.cancel(job().id) // Before the queued retry started.
    hub.hold = null
    await h.whenIdle()
    expect(job().status).toBe('cancelled')
    expect(hub.puts).toHaveLength(1)
  })
})
