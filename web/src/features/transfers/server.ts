/**
 * Copies and moves between nodes run on the hub (M5). This module is the client side: the hub's
 * transfer API, and the latest list of the hub's jobs, which `TransferProvider` polls (about once
 * a second while any job is unfinished, rarely otherwise) and mirrors into the panel's store with
 * `syncServerJobs`.
 *
 * The list is module-level state (like the clipboard) so file operations can read it without the
 * panel: they subscribe to answer conflicts.
 */
import { request } from '../../api/client'
import { ROUTES } from '../../proto/generated'
import type { CreateTransferRequest, ResolveTransferRequest, TransferJob, TransferList } from '../../proto/generated'

let jobs: readonly TransferJob[] = []
/** Bumped whenever an answer from the hub is put into the list, so a poll that started earlier can't undo it. */
let version = 0
/** Bumped by `resetServerJobs`: polls that started before it are dropped, not repeated. */
let epoch = 0
let inflight: Promise<void> | null = null
let again = false
/** Polls that failed in a row (the hub is unreachable or erroring); 0 after one that worked. */
let failures = 0
/** True once a poll answered since the last reset: the list is the hub's, not just what this tab started. */
let loaded = false
const listeners = new Set<() => void>()

function notify() {
  for (const l of [...listeners]) l()
}

function jobUrl(template: string, id: string): string {
  return template.replace('{id}', encodeURIComponent(id))
}

/** Replaces the list (a poll's answer). Keeps the old array when nothing changed (but the first answer is always news). */
function setJobs(next: readonly TransferJob[]) {
  if (loaded && JSON.stringify(next) === JSON.stringify(jobs)) return
  loaded = true
  jobs = next
  notify()
}

/** Puts one job the hub just answered with into the list (in place, or first when new). */
function upsert(job: TransferJob) {
  version++
  const i = jobs.findIndex((j) => j.id === job.id)
  if (i >= 0) {
    if (JSON.stringify(jobs[i]) === JSON.stringify(job)) return
    jobs = jobs.map((j, k) => (k === i ? job : j))
  } else {
    jobs = [job, ...jobs]
  }
  notify()
}

function drop(id: string) {
  version++
  if (!jobs.some((j) => j.id === id)) return
  jobs = jobs.filter((j) => j.id !== id)
  notify()
}

function post(url: string, json?: unknown): Promise<TransferJob> {
  return request<TransferJob>(url, { method: 'POST', json }).then((job) => {
    upsert(job)
    return job
  })
}

/** Starts a job on the hub and shows it in the panel right away (before the next poll). */
export function createTransfer(req: CreateTransferRequest): Promise<TransferJob> {
  return post(ROUTES.transfers, req)
}

/** Answers conflicts of a job (`needs_answer`, or items in `conflict` while it runs). */
export function resolveTransfer(id: string, req: ResolveTransferRequest): Promise<TransferJob> {
  return post(jobUrl(ROUTES.transferResolve, id), req)
}

export function cancelTransfer(id: string): Promise<TransferJob> {
  return post(jobUrl(ROUTES.transferCancel, id))
}

export function pauseTransfer(id: string): Promise<TransferJob> {
  return post(jobUrl(ROUTES.transferPause, id))
}

export function resumeTransfer(id: string): Promise<TransferJob> {
  return post(jobUrl(ROUTES.transferResume, id))
}

export function retryTransfer(id: string): Promise<TransferJob> {
  return post(jobUrl(ROUTES.transferRetry, id))
}

/** Removes a finished job from the hub's history. */
export async function deleteTransfer(id: string): Promise<void> {
  await request<void>(jobUrl(ROUTES.transfer, id), { method: 'DELETE' })
  drop(id)
}

/** Removes every finished job from the hub's history. */
export async function clearTransfers(): Promise<void> {
  await request<void>(ROUTES.transfersClear, { method: 'POST' })
}

/** The hub's jobs as of the last poll (newest first). Stable between changes. */
export function getServerJobs(): readonly TransferJob[] {
  return jobs
}

/** True once the hub answered a poll (since the last reset). */
export function serverJobsLoaded(): boolean {
  return loaded
}

/** Polls that failed in a row since the last one that worked. */
export function pollFailures(): number {
  return failures
}

/** Called whenever `getServerJobs()` changes. Returns the unsubscribe function. */
export function subscribeServerJobs(listener: () => void): () => void {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

/**
 * Polls now instead of waiting for the next tick (after starting or answering a job). Calls that
 * overlap share one request, plus one more afterwards so the caller sees what happened before it
 * asked. A failed poll keeps the old list (the next tick tries again).
 */
export function refreshServerJobs(): Promise<void> {
  if (inflight) {
    again = true
    return inflight
  }
  inflight = (async () => {
    try {
      do {
        again = false
        const started = version
        const startedEpoch = epoch
        try {
          const list = await request<TransferList>(ROUTES.transfers)
          failures = 0
          // The hub answered a mutation while this poll was out: its list may be older than that.
          if (version === started) setJobs(list.jobs)
          else if (epoch === startedEpoch) again = true
        } catch {
          // Offline or signed out: keep what we have, and poll less often until it answers.
          failures++
        }
      } while (again)
    } finally {
      inflight = null
    }
  })()
  return inflight
}

/** Forgets the list (the session ended, or the provider went away). */
export function resetServerJobs(): void {
  version++
  epoch++
  failures = 0
  loaded = false
  if (jobs.length === 0) return
  jobs = []
  notify()
}
