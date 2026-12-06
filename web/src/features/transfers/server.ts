/**
 * Copies and moves between nodes run on the hub (M5). This module is the client side: the hub's
 * transfer API, and the latest list of the hub's jobs, which `TransferProvider` polls (about once
 * a second while any job is unfinished, rarely otherwise) and mirrors into the panel's store with
 * `syncServerJobs`.
 *
 * Contract stub; the transfers builder implements it.
 */
import type { CreateTransferRequest, ResolveTransferRequest, TransferJob } from '../../proto/generated'

/** Starts a job on the hub and shows it in the panel right away (before the next poll). */
export function createTransfer(req: CreateTransferRequest): Promise<TransferJob> {
  void req
  return Promise.reject(new Error('not implemented'))
}

/** Answers conflicts of a job (`needs_answer`, or items in `conflict` while it runs). */
export function resolveTransfer(id: string, req: ResolveTransferRequest): Promise<TransferJob> {
  void id
  void req
  return Promise.reject(new Error('not implemented'))
}

export function cancelTransfer(id: string): Promise<TransferJob> {
  void id
  return Promise.reject(new Error('not implemented'))
}

/** The hub's jobs as of the last poll (newest first). Stable between changes. */
export function getServerJobs(): readonly TransferJob[] {
  return []
}

/** Called whenever `getServerJobs()` changes. Returns the unsubscribe function. */
export function subscribeServerJobs(listener: () => void): () => void {
  void listener
  return () => {}
}

/** Polls now instead of waiting for the next tick (after starting or answering a job). */
export function refreshServerJobs(): Promise<void> {
  return Promise.resolve()
}
