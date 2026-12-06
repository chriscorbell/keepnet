/**
 * The transfer panel's job model (contract between the upload engine, file operations and the
 * panel). A job is one user action: "upload these 120 files", "copy these 3 folders".
 *
 * Two kinds of jobs share it. Uploads and copies or moves within one node run in this tab
 * (`serverId: null`): their owner calls `create`/`update`/`finish`. Copies and moves between
 * nodes (M5) run on the hub (`serverId` set): `syncServerJobs` mirrors the hub's jobs into the
 * store, so they show up after a reload and keep going when the tab closes; their controls call
 * the hub (see `server.ts`).
 */

import type { TransferJob } from '../../proto/generated'

export type JobKind = 'upload' | 'copy' | 'move'

export type JobStatus =
  | 'queued'
  | 'running'
  /** Paused on the user (a conflict dialog is open for it, or a hub job has conflicts to answer). */
  | 'waiting'
  /** Paused by the user (hub jobs); resume continues from the last confirmed byte. */
  | 'paused'
  /** A node the job needs is offline (`waitingFor`); it continues by itself when the node is back. */
  | 'waiting_node'
  | 'done'
  | 'failed'
  | 'cancelled'

/**
 * Verification of a copy between nodes: `checking` (resuming: both nodes re-hash what was copied
 * before), `verifying` (comparing BLAKE3 hashes), `verified` (every copied file matched on both
 * nodes), `mismatch` (a file arrived different and was discarded). Null for jobs without it.
 */
export type Verification = 'checking' | 'verifying' | 'verified' | 'mismatch'

export interface Job {
  id: string
  kind: JobKind
  /** Shown in the panel, e.g. "Uploading 12 files to photos". */
  title: string
  /** Source node (for uploads: the destination node). */
  node: string
  destNode: string
  destDir: string
  status: JobStatus
  bytesDone: number
  /** Null when unknown (copies within a node report items, not bytes). */
  bytesTotal: number | null
  itemsDone: number
  itemsTotal: number
  itemsFailed: number
  itemsSkipped: number
  /** Name of the item being worked on. */
  currentItem: string | null
  /** Smoothed bytes per second while running; null when unknown. */
  speedBps: number | null
  /** Seconds left while running; null when unknown. */
  etaSeconds: number | null
  /** A plain sentence when the job (or some of its items) failed. */
  error: string | null
  createdAt: number
  finishedAt: number | null
  /** The job can be retried (it failed or was cancelled and supplied `retry`). */
  canRetry: boolean
  /** The hub's transfer job id (copies and moves between nodes); null for jobs this tab runs. */
  serverId: string | null
  verification: Verification | null
  /** `waiting_node`: the name of the offline node. */
  waitingFor: string | null
  canPause: boolean
  canResume: boolean
  /** Extra plain sentences shown under the job, e.g. "Kept “a” on node-a: it is read-only there." */
  notes: readonly string[]
}

export interface JobInit {
  kind: JobKind
  title: string
  node: string
  /** Defaults to `node`. */
  destNode?: string
  destDir: string
  bytesTotal?: number | null
  itemsTotal: number
}

export interface JobControls {
  /** Stop the work (abort requests, remove partial uploads). */
  cancel(): void
  /** Start over from where it stopped (resumable uploads continue from their offsets). */
  retry?(): void
  pause?(): void
  resume?(): void
}

export type JobUpdate = Partial<
  Pick<Job, 'status' | 'bytesDone' | 'bytesTotal' | 'itemsDone' | 'itemsTotal' | 'itemsFailed' | 'itemsSkipped' | 'currentItem' | 'error' | 'title'>
>

export interface TransferStore {
  /** Adds a job (status `queued`) and returns its id. */
  create(init: JobInit, controls: JobControls): string
  /** Merges a patch; `bytesDone` updates feed the speed and time-left estimate. */
  update(id: string, patch: JobUpdate): void
  finish(id: string, status: 'done' | 'failed' | 'cancelled', error?: string | null): void
  /** Calls the job's `cancel` and marks it cancelled. */
  cancel(id: string): void
  /** Calls the job's `retry` (if any) and marks it running. */
  retry(id: string): void
  /** Calls the job's `pause` (if `canPause`). Hub jobs then follow the hub's answer. */
  pause(id: string): void
  /** Calls the job's `resume` (if `canResume`). */
  resume(id: string): void
  /**
   * Mirrors the hub's transfer jobs (the full list from `GET /api/v1/transfers`): adds jobs it
   * hasn't seen, updates the others (feeding the speed and time-left estimate from
   * `bytes_done`), and drops `serverId` jobs the hub no longer lists. Jobs without `serverId`
   * are left alone.
   */
  syncServerJobs(jobs: readonly TransferJob[]): void
  remove(id: string): void
  /** Drops every job that is done, failed or cancelled. */
  clearFinished(): void
  subscribe(listener: () => void): () => void
  /** Newest first. Stable between changes (for useSyncExternalStore). */
  getSnapshot(): readonly Job[]
}
