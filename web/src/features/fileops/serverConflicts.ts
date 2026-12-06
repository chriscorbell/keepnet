import type { FileEntry, ResolveTransferRequest, TransferItem, TransferJob } from '../../proto/generated'
import type { ConflictChoice, ConflictInfo, ConflictResolver } from './conflictTypes'

export interface ServerConflictDeps {
  getJobs(): readonly TransferJob[]
  subscribe(listener: () => void): () => void
  resolver: ConflictResolver
  /** Answers with the job as the hub has it now. */
  resolve(id: string, req: ResolveTransferRequest): Promise<TransferJob | void>
  cancel(id: string): Promise<unknown>
  /** Polls the hub's job list now. */
  refresh(): Promise<void>
  /** A failed answer (the job is gone, the hub is unreachable). */
  onError(error: unknown): void
}

interface Question {
  job: TransferJob
  item: TransferItem & { existing: FileEntry }
  /** Every conflicted item of the job that isn't being answered already (this one first). */
  open: Array<TransferItem & { existing: FileEntry }>
}

/** How long an item whose answer failed waits before it is asked about again. */
export const RETRY_ASK_MS = 5000

const keyOf = (job: TransferJob, item: TransferItem) => `${job.id}\n${item.source}`

const conflicted = (job: TransferJob): Array<TransferItem & { existing: FileEntry }> =>
  job.items.filter((i): i is TransferItem & { existing: FileEntry } => i.status === 'conflict' && i.existing !== undefined)

/** The dialog's description of a hub job's conflicted item. */
export function conflictInfoFor(job: TransferJob, item: TransferItem & { existing: FileEntry }, remaining: number): ConflictInfo {
  return {
    operation: job.kind,
    node: job.dest_node,
    destDir: job.dest_dir,
    name: item.name,
    existing: item.existing,
    incoming: {
      name: item.name,
      kind: item.kind,
      size: item.kind === 'file' ? item.bytes_total : undefined,
      node: job.source_node,
      path: item.source,
    },
    remaining,
  }
}

/**
 * Asks the user about every name conflict of the hub's transfer jobs, one question at a time,
 * with the same dialog uploads and local copies use. "Apply to all" answers every conflicted item
 * of that job in one call; Cancel cancels the job. A question is withdrawn when its item stops
 * being a conflict meanwhile (the job was cancelled, someone answered in another tab). An item
 * is never asked about again while its answer is on its way; one whose answer failed is asked about
 * again after a pause. Returns a function that stops it.
 */
export function startServerConflicts(deps: ServerConflictDeps): () => void {
  /** Items whose answer was sent and not yet seen in a fresh job list, or that couldn't be answered. */
  const answered = new Set<string>()
  /** Items whose answer failed: asked about again once this time (ms) has passed, if still conflicts. */
  const retryAt = new Map<string, number>()
  let retryTimer: ReturnType<typeof setTimeout> | undefined
  let stopped = false
  let asking = false
  /** The question on screen. */
  let shown: { key: string; ac: AbortController; withdrawn: boolean } | null = null

  const liveKeys = (): Set<string> => {
    const live = new Set<string>()
    for (const job of deps.getJobs()) for (const i of conflicted(job)) live.add(keyOf(job, i))
    return live
  }

  const next = (): Question | null => {
    // An answer that took effect (or an item that is gone) no longer needs remembering.
    const live = liveKeys()
    for (const key of answered) if (!live.has(key)) answered.delete(key)
    const now = Date.now()
    for (const [key, at] of retryAt) if (!live.has(key) || at <= now) retryAt.delete(key)
    for (const job of deps.getJobs()) {
      const open = conflicted(job).filter((i) => !answered.has(keyOf(job, i)) && !retryAt.has(keyOf(job, i)))
      if (open[0]) return { job, item: open[0], open }
    }
    return null
  }

  const withdraw = () => {
    if (!shown || shown.withdrawn) return
    shown.withdrawn = true
    shown.ac.abort()
  }

  async function pump(): Promise<void> {
    if (asking || stopped) return
    asking = true
    try {
      for (let q = next(); q && !stopped; q = next()) {
        const question = { key: keyOf(q.job, q.item), ac: new AbortController(), withdrawn: false }
        shown = question
        let choice: ConflictChoice
        try {
          choice = await deps.resolver(conflictInfoFor(q.job, q.item, q.open.length - 1), question.ac.signal)
        } finally {
          shown = null
        }
        if (question.withdrawn || stopped) continue
        const sent = choice.mode === 'cancel' ? [q.item] : choice.applyToAll ? q.open : [q.item]
        for (const i of sent) answered.add(keyOf(q.job, i))
        let after: TransferJob | void = undefined
        try {
          if (choice.mode === 'cancel') await deps.cancel(q.job.id)
          else after = await deps.resolve(q.job.id, { answers: sent.map((i) => ({ source: i.source, conflict: choice.mode })) })
        } catch (e) {
          // Asking again right away would loop: ask again after a pause, if they're still conflicts then.
          deps.onError(e)
          const at = Date.now() + RETRY_ASK_MS
          for (const i of sent) {
            answered.delete(keyOf(q.job, i))
            retryAt.set(keyOf(q.job, i), at)
          }
          clearTimeout(retryTimer)
          retryTimer = setTimeout(() => void pump(), RETRY_ASK_MS)
          continue
        }
        await deps.refresh().catch(() => undefined)
        // An item the hub no longer lists as a conflict is free again, so a conflict that comes
        // back (the name was taken meanwhile) is asked about. One the hub still lists as one stays
        // marked until it stops being one.
        for (const i of sent) {
          const now = after ? after.items.find((x) => x.source === i.source) : undefined
          if (now && now.status !== 'conflict') answered.delete(keyOf(q.job, i))
        }
      }
    } finally {
      asking = false
    }
  }

  const unsubscribe = deps.subscribe(() => {
    if (stopped) return
    // The question on screen is out of date when its item is no longer a conflict (job cancelled, answered elsewhere).
    if (shown && !liveKeys().has(shown.key)) withdraw()
    void pump()
  })
  void pump()
  return () => {
    stopped = true
    clearTimeout(retryTimer)
    unsubscribe()
    withdraw()
  }
}
