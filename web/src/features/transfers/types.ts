/**
 * The transfer panel's job model (contract between the upload engine, file operations and the
 * panel). A job is one user action: "upload these 120 files", "copy these 3 folders". M5 adds
 * node-to-node copies and moves as more `JobKind`s on the same model.
 */

export type JobKind = 'upload' | 'copy' | 'move'

export type JobStatus =
  | 'queued'
  | 'running'
  /** Paused on the user (a conflict dialog is open for it). */
  | 'waiting'
  | 'done'
  | 'failed'
  | 'cancelled'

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
  remove(id: string): void
  /** Drops every job that is done, failed or cancelled. */
  clearFinished(): void
  subscribe(listener: () => void): () => void
  /** Newest first. Stable between changes (for useSyncExternalStore). */
  getSnapshot(): readonly Job[]
}
