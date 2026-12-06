/**
 * The in-memory transfer job store behind the panel (see `types.ts` for the contract). It owns
 * ids, status changes, and the speed and time-left estimates; the work itself (uploads, copies)
 * lives with whoever creates the job. Pure apart from an injectable clock, so it is easy to test.
 */
import type { Job, JobControls, JobInit, JobUpdate, TransferStore } from './types'

export interface TransferStoreOptions {
  /** Milliseconds since an arbitrary start; defaults to `Date.now`. */
  now?: () => number
}

/** Weight of the newest sample in the speed average. */
const SMOOTHING = 0.3
/** Byte updates closer together than this are folded into the next sample (events can arrive in bursts). */
const MIN_SAMPLE_MS = 250

interface Entry {
  job: Job
  controls: JobControls
  /** Time and byte count of the last speed sample. */
  sampleAt: number
  sampleBytes: number
}

const FINISHED = new Set<Job['status']>(['done', 'failed', 'cancelled'])

export const isFinished = (job: Pick<Job, 'status'>): boolean => FINISHED.has(job.status)
export const isActive = (job: Pick<Job, 'status'>): boolean => !FINISHED.has(job.status)

export function createTransferStore(options: TransferStoreOptions = {}): TransferStore {
  const now = options.now ?? Date.now
  const entries = new Map<string, Entry>()
  /** Newest first. */
  let order: string[] = []
  let snapshot: readonly Job[] = []
  let seq = 0
  const listeners = new Set<() => void>()

  const publish = () => {
    snapshot = order.map((id) => entries.get(id)!.job)
    for (const l of [...listeners]) l()
  }

  const resample = (e: Entry) => {
    e.sampleAt = now()
    e.sampleBytes = e.job.bytesDone
  }

  /** Folds a new byte count into the smoothed speed. */
  function sampleSpeed(e: Entry, job: Job): Job {
    if (job.status !== 'running') return { ...job, speedBps: null, etaSeconds: null }
    const t = now()
    const dt = t - e.sampleAt
    if (job.bytesDone < e.sampleBytes) {
      // Bytes went backwards (a resumed chunk): start measuring again from here.
      resample(e)
      return job
    }
    if (dt < MIN_SAMPLE_MS) return withEta(job)
    const rate = ((job.bytesDone - e.sampleBytes) * 1000) / dt
    const speed = job.speedBps === null ? rate : SMOOTHING * rate + (1 - SMOOTHING) * job.speedBps
    e.sampleAt = t
    e.sampleBytes = job.bytesDone
    return withEta({ ...job, speedBps: speed })
  }

  function withEta(job: Job): Job {
    const { speedBps, bytesTotal } = job
    if (speedBps === null || speedBps <= 0 || bytesTotal === null) return { ...job, etaSeconds: null }
    return { ...job, etaSeconds: Math.max(0, (bytesTotal - job.bytesDone) / speedBps) }
  }

  function apply(e: Entry, patch: JobUpdate): Job {
    const before = e.job
    let job: Job = { ...before, ...patch }
    if (job.status !== before.status) {
      // Waiting for the user (or starting over) must not drag the speed down: measure afresh.
      if (job.status === 'running') {
        e.job = job
        resample(e)
        job = { ...job, speedBps: null, etaSeconds: null }
      } else {
        job = { ...job, speedBps: null, etaSeconds: null }
      }
    } else if (job.bytesDone !== before.bytesDone || job.bytesTotal !== before.bytesTotal) {
      job = sampleSpeed(e, job)
    }
    return job
  }

  function finish(id: string, status: 'done' | 'failed' | 'cancelled', error: string | null = null) {
    const e = entries.get(id)
    if (!e || isFinished(e.job)) return
    e.job = {
      ...e.job,
      status,
      error: error ?? e.job.error,
      currentItem: null,
      speedBps: null,
      etaSeconds: null,
      finishedAt: now(),
      canRetry: status !== 'done' && e.controls.retry !== undefined,
    }
    publish()
  }

  return {
    create(init: JobInit, controls: JobControls): string {
      const id = `job-${++seq}`
      const t = now()
      const job: Job = {
        id,
        kind: init.kind,
        title: init.title,
        node: init.node,
        destNode: init.destNode ?? init.node,
        destDir: init.destDir,
        status: 'queued',
        bytesDone: 0,
        bytesTotal: init.bytesTotal ?? null,
        itemsDone: 0,
        itemsTotal: init.itemsTotal,
        itemsFailed: 0,
        itemsSkipped: 0,
        currentItem: null,
        speedBps: null,
        etaSeconds: null,
        error: null,
        createdAt: t,
        finishedAt: null,
        canRetry: false,
        serverId: null,
        verification: null,
        waitingFor: null,
        canPause: false,
        canResume: false,
        notes: [],
      }
      entries.set(id, { job, controls, sampleAt: t, sampleBytes: 0 })
      order = [id, ...order]
      publish()
      return id
    },

    update(id, patch) {
      const e = entries.get(id)
      if (!e || isFinished(e.job)) return
      // `finish` and `cancel` are the only ways out of a running job.
      if (patch.status && FINISHED.has(patch.status)) return
      const next = apply(e, patch)
      e.job = next
      publish()
    },

    finish,

    cancel(id) {
      const e = entries.get(id)
      if (!e || isFinished(e.job)) return
      e.controls.cancel()
      // The work may have finished the job itself while winding down (it calls `finish`).
      finish(id, 'cancelled')
    },

    retry(id) {
      const e = entries.get(id)
      if (!e || !e.job.canRetry || !e.controls.retry) return
      e.job = {
        ...e.job,
        status: 'running',
        error: null,
        finishedAt: null,
        canRetry: false,
        speedBps: null,
        etaSeconds: null,
      }
      resample(e)
      publish()
      e.controls.retry()
    },

    // M5 contract stubs; the transfers builder implements them.
    pause(id) {
      entries.get(id)?.controls.pause?.()
    },

    resume(id) {
      entries.get(id)?.controls.resume?.()
    },

    syncServerJobs() {},

    remove(id) {
      if (!entries.delete(id)) return
      order = order.filter((x) => x !== id)
      publish()
    },

    clearFinished() {
      const keep = order.filter((id) => !isFinished(entries.get(id)!.job))
      if (keep.length === order.length) return
      for (const id of order) if (!keep.includes(id)) entries.delete(id)
      order = keep
      publish()
    },

    subscribe(listener) {
      listeners.add(listener)
      return () => {
        listeners.delete(listener)
      }
    },

    getSnapshot: () => snapshot,
  }
}
