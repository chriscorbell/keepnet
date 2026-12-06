/**
 * The upload engine: one transfer job per user action, up to three files in flight, 8 MB chunks
 * that resume from the offset the agent has confirmed. See `api.ts` for the hub calls and
 * `crates/keepnet-proto/src/api/files_write.rs` for the protocol.
 */
import { ApiError, describeError, isApiError } from '../../api/client'
import { baseName, joinPath, parentPath } from '../../app/paths'
import { UPLOAD_CHUNK_BYTES, type ConflictMode, type FileEntry, type FinishUploadRequest, type ItemResult, type UploadSession } from '../../proto/generated'
import { notifyFolderChanged } from '../fileops/changes'
import type { ConflictChoiceMode, ConflictResolver } from '../fileops/conflictTypes'
import { createConflictPolicy } from '../fileops/conflicts'
import type { TransferStore } from '../transfers/types'
import { httpUploadApi, type UploadApi } from './api'
import type { UploadItem } from './traverse'

export interface StartUploadOptions {
  node: string
  /** Wire path of the destination folder. */
  dir: string
  items: readonly UploadItem[]
  store: TransferStore
  resolveConflict: ConflictResolver
  /** Defaults to the hub over HTTP; tests pass a fake. */
  api?: UploadApi
  /** Waits between retries; tests pass an instant one. */
  sleep?: (ms: number, signal?: AbortSignal) => Promise<void>
  /** Clock for throttling progress updates. */
  now?: () => number
  /** Files in flight at once. Default 3. */
  concurrency?: number
  /** Default `UPLOAD_CHUNK_BYTES`. */
  chunkBytes?: number
}

export interface UploadHandle {
  /** Empty when there was nothing to upload (no job was created). */
  jobId: string
  /** Resolves when the current run (the first, or the latest retry) has stopped. */
  whenIdle(): Promise<void>
}

/** Attempts per request or chunk before giving up. */
const MAX_TRIES = 5
const BACKOFF_MS = [500, 1000, 2000, 4000]
const PROGRESS_EVERY_MS = 100
const NOTIFY_EVERY_MS = 350

type FileStatus = 'pending' | 'done' | 'skipped' | 'failed'

interface FileState {
  item: UploadItem
  size: number
  name: string
  /** Wire path of the folder the file lands in (below the destination for dropped folders). */
  parent: string
  status: FileStatus
  session: UploadSession | null
  /** Bytes counted toward the job so far. */
  sent: number
}

/** Thrown to unwind a file's upload when the whole job is being cancelled. */
class Cancelled extends Error {}

const isAbort = (e: unknown) => e instanceof Error && e.name === 'AbortError'

/** Errors worth another try: the network, an offline node, a gateway or server hiccup. A full disk (507) is not one. */
const TRANSIENT = new Set(['network', 'node_offline', 'timeout', 'internal', 'io', 'rate_limited'])
function isTransient(e: unknown): boolean {
  return isApiError(e) && TRANSIENT.has(e.code) && e.status !== 507
}

/** Errors that mean nothing else will work right now, so the job stops instead of failing every file. */
const isOutage = (e: unknown) => isApiError(e) && (e.code === 'network' || e.code === 'node_offline')

const retryDelay = (attempt: number, e: unknown) =>
  isApiError(e) && e.retryAfterMs ? e.retryAfterMs : (BACKOFF_MS[Math.min(attempt, BACKOFF_MS.length - 1)] ?? 4000)

function realSleep(ms: number, signal?: AbortSignal): Promise<void> {
  return new Promise((resolve, reject) => {
    if (signal?.aborted) return reject(new DOMException('Aborted', 'AbortError'))
    const onAbort = () => {
      clearTimeout(timer)
      reject(new DOMException('Aborted', 'AbortError'))
    }
    const timer = setTimeout(() => {
      signal?.removeEventListener('abort', onAbort)
      resolve()
    }, ms)
    signal?.addEventListener('abort', onAbort, { once: true })
  })
}

function titleFor(files: readonly FileState[], dir: string, node: string, verb: string): string {
  const folder = dir === '/' ? node : baseName(dir)
  const what = files.length === 1 ? files[0]!.name : `${files.length} files`
  return `${verb} ${what} to ${folder}`
}

export function startUpload(opts: StartUploadOptions): UploadHandle {
  const { node, dir, store, resolveConflict } = opts
  const api = opts.api ?? httpUploadApi
  const sleep = opts.sleep ?? realSleep
  const now = opts.now ?? Date.now
  const concurrency = Math.max(1, opts.concurrency ?? 3)
  const chunkBytes = Math.max(1, opts.chunkBytes ?? UPLOAD_CHUNK_BYTES)

  const files: FileState[] = opts.items.map((item) => {
    const rel = item.relativePath.replace(/^\/+/, '')
    const sub = parentPath(`/${rel}`)
    return {
      item,
      size: item.file.size,
      name: baseName(rel) || item.file.name,
      parent: sub === '/' ? dir : joinPath(dir, sub.slice(1)),
      status: 'pending',
      session: null,
      sent: 0,
    }
  })
  if (files.length === 0) return { jobId: '', whenIdle: async () => undefined }

  // Bumped by every retry; a run whose number is no longer current doesn't touch the job any more.
  let generation = 0

  // Per-run state, reset by `run`.
  let controller = new AbortController()
  let cancelled = false
  let remembered: ConflictChoiceMode | null = null
  let waiting = 0
  let askChain: Promise<unknown> = Promise.resolve()
  let outage: unknown = null
  let firstError: string | null = null

  // Job totals.
  let sentTotal = 0
  let itemsDone = 0
  let itemsSkipped = 0
  let itemsFailed = 0
  let current: string | null = null
  let lastPush = -Infinity

  const jobId = store.create(
    {
      kind: 'upload',
      title: titleFor(files, dir, node, 'Uploading'),
      node,
      destDir: dir,
      bytesTotal: files.reduce((sum, f) => sum + f.size, 0),
      itemsTotal: files.length,
    },
    {
      cancel: () => requestCancel(),
      retry: () => {
        // A run that was cancelled may still be winding down: its late `finish('cancelled')` must not
        // land on the job after this retry set it running, so the new run gets a new generation.
        const mine = ++generation
        idle = idle.then(() => guardedRun(mine))
      },
    },
  )

  // The newest run a cancel applies to: a retry queued behind a winding-down run, then cancelled
  // again before it started, must not start at all.
  let cancelledGeneration = -1
  const requestCancel = () => {
    cancelled = true
    cancelledGeneration = generation
    controller.abort()
  }

  function push(force = false) {
    const t = now()
    if (!force && t - lastPush < PROGRESS_EVERY_MS) return
    lastPush = t
    store.update(jobId, { bytesDone: sentTotal, itemsDone, itemsSkipped, itemsFailed, currentItem: current })
  }

  function setSent(f: FileState, n: number) {
    sentTotal += n - f.sent
    f.sent = n
  }

  // Tell open folder views what changed, a few times a second at most.
  const dirty = new Set<string>()
  let notifyTimer: ReturnType<typeof setTimeout> | null = null
  function flushNotify() {
    if (notifyTimer !== null) clearTimeout(notifyTimer)
    notifyTimer = null
    for (const d of dirty) notifyFolderChanged(node, d)
    dirty.clear()
  }
  function scheduleNotify(folder: string) {
    dirty.add(folder)
    notifyTimer ??= setTimeout(flushNotify, NOTIFY_EVERY_MS)
  }

  function setWaiting(delta: number) {
    waiting += delta
    store.update(jobId, { status: waiting > 0 ? 'waiting' : 'running' })
  }

  async function withRetry<T>(fn: () => Promise<T>): Promise<T> {
    const signal = controller.signal
    for (let attempt = 0; ; attempt++) {
      try {
        return await fn()
      } catch (e) {
        if (signal.aborted || isAbort(e) || !isTransient(e) || attempt >= MAX_TRIES - 1) throw e
        await sleep(retryDelay(attempt, e), signal)
      }
    }
  }

  // Remembers an "apply to all" answer, so later files skip the extra round trip and the dialog.
  // The run's signal goes along, so cancelling the job withdraws its dialog; an answer that arrives
  // after that is ignored (and never remembered for a later retry).
  const spy: ConflictResolver = async (info) => {
    const signal = controller.signal
    const choice = await resolveConflict(info, signal)
    if (signal.aborted) return { mode: 'cancel' }
    if (choice.mode !== 'cancel' && choice.applyToAll) remembered = choice.mode
    return choice
  }
  let policy = createConflictPolicy(spy)

  /** Asks about one conflict. One dialog at a time; "apply to all" answers the ones queued behind it. */
  function ask(f: FileState, existing: FileEntry | undefined, remaining: number) {
    const signal = controller.signal
    const turn = askChain.then(async (): Promise<ConflictChoiceMode | 'cancel'> => {
      if (remembered) return remembered
      if (signal.aborted) return 'cancel'
      if (!existing) throw new ApiError('bad_response', 0, 'The hub reported a name clash without saying what is in the way.')
      setWaiting(1)
      try {
        const aborted = new Promise<'cancel'>((resolve) => signal.addEventListener('abort', () => resolve('cancel'), { once: true }))
        return await Promise.race([
          policy({
            operation: 'upload',
            node,
            destDir: f.parent,
            name: f.name,
            existing,
            incoming: { name: f.name, kind: 'file', size: f.size, mtime_ms: f.item.file.lastModified || undefined },
            remaining,
          }),
          aborted,
        ])
      } finally {
        setWaiting(-1)
      }
    })
    askChain = turn.catch(() => undefined)
    return turn.then((choice) => {
      if (choice === 'cancel') {
        requestCancel()
        throw new Cancelled()
      }
      return choice
    })
  }

  function markDone(f: FileState) {
    f.status = 'done'
    f.session = null
    setSent(f, f.size)
    itemsDone++
    push(true)
    scheduleNotify(f.parent)
  }

  function markSkipped(f: FileState) {
    f.status = 'skipped'
    f.session = null
    setSent(f, f.size)
    itemsDone++
    itemsSkipped++
    push(true)
  }

  const queueRemaining = () => files.filter((f) => f.status === 'pending').length

  async function openSession(f: FileState): Promise<UploadSession | null> {
    const signal = controller.signal
    let mode: ConflictMode = remembered ?? 'ask'
    for (;;) {
      const res = await withRetry(() =>
        api.createUpload(
          node,
          {
            dir,
            relative_path: f.item.relativePath.replace(/^\/+/, ''),
            size: f.size,
            mtime_ms: f.item.file.lastModified || undefined,
            conflict: mode,
          },
          signal,
        ),
      )
      if (res.status === 'ready' && res.session) return res.session
      if (res.status === 'skipped') return null
      if (res.status !== 'conflict') throw new ApiError('bad_response', 0, 'The hub sent a response the UI could not read.')
      if (mode !== 'ask') throw new ApiError('conflict', 409, '')
      const choice = await ask(f, res.existing, Math.max(0, queueRemaining() - 1))
      if (choice === 'skip') return null
      mode = choice
    }
  }

  async function sendBytes(f: FileState, first: UploadSession) {
    const signal = controller.signal
    const id = first.id
    let offset = first.offset
    let tries = 0
    setSent(f, offset)
    while (offset < f.size) {
      const end = Math.min(offset + chunkBytes, f.size)
      const from = offset
      try {
        const confirmed = await api.putChunk(id, from, f.item.file.slice(from, end), {
          signal,
          onProgress: (loaded) => {
            setSent(f, from + loaded)
            push()
          },
        })
        f.session = confirmed
        offset = confirmed.offset
        setSent(f, offset)
        push(true)
        if (offset > from) tries = 0
        else if (++tries >= MAX_TRIES) throw new ApiError('internal', 500, 'The node is not accepting data.')
      } catch (e) {
        if (signal.aborted || isAbort(e) || !isApiError(e)) throw e
        // 416 means our offset is stale; anything transient may or may not have landed. Ask where the agent is.
        const stale = e.code === 'range_not_satisfiable'
        if (!stale && !isTransient(e)) throw e
        if (++tries >= MAX_TRIES) throw e
        if (!stale) await sleep(retryDelay(tries - 1, e), signal)
        const s = await withRetry(() => api.getUpload(id, signal))
        f.session = s
        offset = s.offset
        setSent(f, offset)
        push(true)
      }
    }
  }

  /**
   * A repeated finish that comes back `not_found`: the first one may have worked with its answer lost
   * (the hub forgets the session once it is done). Look at the target; a file of the right size is ours.
   */
  async function landedFile(f: FileState): Promise<ItemResult | null> {
    const path = f.session?.path
    if (!path) return null
    try {
      const found = await api.statEntry(node, path, controller.signal)
      const modified = f.item.file.lastModified
      // The agent keeps the file's own modification time; allow for coarse filesystems.
      const sameTime = !modified || found.mtime_ms === undefined || Math.abs(found.mtime_ms - modified) <= 2000
      return found.kind === 'file' && found.size === f.size && sameTime ? { source: path, status: 'done', entry: found } : null
    } catch {
      return null
    }
  }

  async function finishFile(f: FileState, id: string) {
    const signal = controller.signal
    let body: FinishUploadRequest = remembered ? { conflict: remembered } : {}
    for (;;) {
      let calls = 0
      const r = await withRetry(async () => {
        calls++
        try {
          return await api.finishUpload(id, body, signal)
        } catch (e) {
          if (calls > 1 && isApiError(e) && e.code === 'not_found' && !signal.aborted) {
            const landed = await landedFile(f)
            if (landed) return landed
          }
          throw e
        }
      })
      if (r.status === 'done') return markDone(f)
      if (r.status === 'skipped') return markSkipped(f)
      if (r.status === 'failed') {
        throw new ApiError(r.error?.code ?? 'internal', 0, r.error?.message ?? 'The upload could not be finished.', r.error?.retry_after_ms)
      }
      // The name was taken while the bytes were on their way.
      if (body.conflict) throw new ApiError('conflict', 409, '')
      body = { conflict: await ask(f, r.existing, Math.max(0, queueRemaining() - 1)) }
    }
  }

  async function uploadFile(f: FileState) {
    const signal = controller.signal
    current = f.name
    push()
    let session: UploadSession | null = null
    if (f.session) {
      try {
        session = await withRetry(() => api.getUpload(f.session!.id, signal))
      } catch (e) {
        if (signal.aborted || isAbort(e) || !(isApiError(e) && e.code === 'not_found')) throw e
        f.session = null // The agent dropped it (cleanup, restart): start over.
        setSent(f, 0)
      }
    }
    session ??= await openSession(f)
    if (!session) return markSkipped(f)
    f.session = session
    await sendBytes(f, session)
    await finishFile(f, session.id)
  }

  async function processFile(f: FileState) {
    try {
      await uploadFile(f)
    } catch (e) {
      if (e instanceof Cancelled || controller.signal.aborted || isAbort(e)) return
      f.status = 'failed'
      itemsFailed++
      firstError ??= describeError(e)
      if (isOutage(e)) outage ??= e
      if (!isTransient(e) && f.session) {
        // The session is of no further use: don't leave a partial file behind.
        const id = f.session.id
        f.session = null
        setSent(f, 0)
        void api.abortUpload(id).catch(() => undefined)
      }
      push(true)
    }
  }

  async function run(token: number) {
    if (token <= cancelledGeneration) return
    controller = new AbortController()
    cancelled = false
    remembered = null
    policy = createConflictPolicy(spy)
    waiting = 0
    askChain = Promise.resolve()
    outage = null
    firstError = null
    for (const f of files) if (f.status === 'failed') f.status = 'pending'
    itemsDone = files.filter((f) => f.status === 'done' || f.status === 'skipped').length
    itemsSkipped = files.filter((f) => f.status === 'skipped').length
    itemsFailed = 0
    sentTotal = files.reduce((sum, f) => sum + f.sent, 0)

    store.update(jobId, { status: 'running', error: null })
    push(true)

    const queue = files.filter((f) => f.status === 'pending')
    const worker = async () => {
      while (!controller.signal.aborted && outage === null) {
        const f = queue.shift()
        if (!f) return
        await processFile(f)
      }
    }
    await Promise.all(Array.from({ length: Math.min(concurrency, queue.length) }, worker))

    dirty.add(dir)
    flushNotify()
    current = null

    if (cancelled) {
      // Remove what is on the agent; what was already finished stays.
      const open = files.filter((f) => f.session)
      await Promise.allSettled(open.map((f) => api.abortUpload(f.session!.id)))
      for (const f of open) {
        f.session = null
        setSent(f, 0)
      }
      if (token !== generation) return
      push(true)
      store.finish(jobId, 'cancelled')
      return
    }

    if (token !== generation) return
    push(true)
    const failed = files.filter((f) => f.status === 'failed').length
    const left = files.filter((f) => f.status === 'pending').length
    if (failed === 0 && left === 0) {
      store.update(jobId, { title: titleFor(files, dir, node, 'Uploaded') })
      store.finish(jobId, 'done')
    } else {
      store.finish(jobId, 'failed', firstError ?? (outage ? describeError(outage) : 'Some files were not uploaded.'))
    }
  }

  // A run that throws (a bug, not an upload error) must still end the job, or it would stay
  // "running" forever and keep the leave-page warning on.
  const guardedRun = (token: number) =>
    run(token).catch((e: unknown) => {
      if (token === generation) store.finish(jobId, 'failed', describeError(e))
    })
  let idle: Promise<void> = guardedRun(0)
  return { jobId, whenIdle: () => idle }
}
