/**
 * The in-memory transfer job store behind the panel (see `types.ts` for the contract). It owns
 * ids, status changes, and the speed and time-left estimates; the work itself (uploads, copies)
 * lives with whoever creates the job. Pure apart from an injectable clock, so it is easy to test.
 */
import { describeError, isApiError } from '../../api/client'
import type { TransferJob } from '../../proto/generated'
import { serverJobFields, serverJobId } from './serverJobs'
import {
  cancelTransfer,
  clearTransfers,
  deleteTransfer,
  pauseTransfer,
  refreshServerJobs,
  resumeTransfer,
  retryTransfer,
} from './server'
import type { Job, JobControls, JobInit, TransferStore } from './types'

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
  /** Hub jobs: the hub's last answer, and a problem with the user's last control action. */
  server?: { updatedAt: number; controlError: string | null }
}

const FINISHED = new Set<Job['status']>(['done', 'failed', 'cancelled'])

const HUB_FINISHED = new Set<TransferJob['state']>(['done', 'failed', 'cancelled'])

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
      // Bytes went backwards (a file started over): start measuring again from here.
      e.sampleAt = t
      e.sampleBytes = job.bytesDone
      return { ...job, speedBps: null, etaSeconds: null }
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
    // Every byte is there but the last file is still being verified or finished: no time to show.
    if (speedBps === null || speedBps <= 0 || bytesTotal === null || job.bytesDone >= bytesTotal) return { ...job, etaSeconds: null }
    return { ...job, etaSeconds: Math.max(0, (bytesTotal - job.bytesDone) / speedBps) }
  }

  function apply(e: Entry, patch: Partial<Job>): Job {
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

  /** Hub ids the user dismissed that the hub may still list for a moment. */
  const dismissed = new Set<string>()

  const sameJob = (a: Job, b: Job): boolean => {
    for (const key of Object.keys(a) as (keyof Job)[]) {
      if (key === 'notes') continue
      if (a[key] !== b[key]) return false
    }
    return a.notes.length === b.notes.length && a.notes.every((n, i) => n === b.notes[i])
  }

  /** Runs a call to the hub for a job; the hub's answer arrives through the next sync. */
  function hubCall(id: string, call: (serverId: string) => Promise<unknown>) {
    const e = entries.get(id)
    if (!e?.job.serverId || !e.server) return
    const serverId = e.job.serverId
    if (e.server.controlError !== null) {
      e.server.controlError = null
      e.job = { ...e.job, error: null }
      publish()
    }
    call(serverId)
      .catch((err: unknown) => {
        const cur = entries.get(id)
        if (!cur?.server) return
        const message = describeError(err)
        cur.server.controlError = message
        cur.job = { ...cur.job, error: message }
        publish()
      })
      .finally(() => void refreshServerJobs())
  }

  function serverControls(id: string): JobControls {
    return {
      cancel: () => hubCall(id, cancelTransfer),
      retry: () => hubCall(id, retryTransfer),
      pause: () => hubCall(id, pauseTransfer),
      resume: () => hubCall(id, resumeTransfer),
    }
  }

  /** Folds the hub's answer for a job into its entry. Returns true when the job changed. */
  function updateServerEntry(e: Entry, t: TransferJob): boolean {
    const server = e.server!
    if (server.updatedAt !== t.updated_at_ms) server.controlError = null
    server.updatedAt = t.updated_at_ms
    const fields = serverJobFields(t)
    if (server.controlError !== null) fields.error = server.controlError
    const before = e.job
    let job = apply(e, fields)
    // Bytes that stood still for a poll or two must pull the speed down, too.
    if (before.status === 'running' && job.status === 'running' && job.bytesDone === before.bytesDone && job.bytesTotal === before.bytesTotal) {
      job = sampleSpeed(e, job)
    }
    e.job = job
    return !sameJob(before, job)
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
      // A hub job follows what the hub says (the next sync); it may refuse (already done).
      if (e.job.serverId !== null) return
      // The work may have finished the job itself while winding down (it calls `finish`).
      finish(id, 'cancelled')
    },

    retry(id) {
      const e = entries.get(id)
      if (!e || !e.job.canRetry || !e.controls.retry) return
      if (e.job.serverId !== null) {
        e.controls.retry()
        return
      }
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

    pause(id) {
      const e = entries.get(id)
      if (e && (e.job.serverId === null || e.job.canPause)) e.controls.pause?.()
    },

    resume(id) {
      const e = entries.get(id)
      if (e && (e.job.serverId === null || e.job.canResume)) e.controls.resume?.()
    },

    syncServerJobs(list) {
      let changed = false
      const listed = new Set(list.map((t) => t.id))
      for (const hubId of dismissed) if (!listed.has(hubId)) dismissed.delete(hubId)
      // A dismissed job that runs again (retried from another tab before the clear reached the
      // hub, which keeps unfinished jobs) shows up again.
      for (const t of list) if (dismissed.has(t.id) && !HUB_FINISHED.has(t.state)) dismissed.delete(t.id)
      // Jobs the hub no longer lists (cleared, or its history trimmed) go away here too.
      for (const id of order) {
        const e = entries.get(id)!
        if (e.job.serverId !== null && !listed.has(e.job.serverId)) {
          entries.delete(id)
          changed = true
        }
      }
      const added: string[] = []
      for (const t of list) {
        if (dismissed.has(t.id)) continue
        const id = serverJobId(t.id)
        const e = entries.get(id)
        if (e) {
          if (updateServerEntry(e, t)) changed = true
          continue
        }
        const t0 = now()
        const fields = serverJobFields(t)
        const job: Job = { ...fields, id, speedBps: null, etaSeconds: null }
        entries.set(id, { job, controls: serverControls(id), sampleAt: t0, sampleBytes: job.bytesDone, server: { updatedAt: t.updated_at_ms, controlError: null } })
        added.push(id)
        changed = true
      }
      if (!changed) return
      // The hub lists newest first; new jobs go in front of what the panel already shows.
      order = [...added, ...order.filter((id) => entries.has(id))]
      publish()
    },

    remove(id) {
      const e = entries.get(id)
      if (!e) return
      const serverId = e.job.serverId
      if (serverId !== null) {
        // The hub keeps unfinished jobs; only a finished one can be dismissed.
        if (!isFinished(e.job)) return
        dismissed.add(serverId)
        void deleteTransfer(serverId)
          .catch((err: unknown) => {
            // Already gone is fine; otherwise it comes back with the next poll.
            if (!(isApiError(err) && err.status === 404)) dismissed.delete(serverId)
          })
          .finally(() => void refreshServerJobs())
      }
      entries.delete(id)
      order = order.filter((x) => x !== id)
      publish()
    },

    clearFinished() {
      const keep = order.filter((id) => !isFinished(entries.get(id)!.job))
      if (keep.length === order.length) return
      const hubIds: string[] = []
      for (const id of order) {
        if (keep.includes(id)) continue
        const serverId = entries.get(id)!.job.serverId
        if (serverId !== null) hubIds.push(serverId)
        entries.delete(id)
      }
      order = keep
      publish()
      if (hubIds.length > 0) {
        for (const h of hubIds) dismissed.add(h)
        void clearTransfers()
          .catch(() => {
            for (const h of hubIds) dismissed.delete(h)
          })
          .finally(() => void refreshServerJobs())
      }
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
