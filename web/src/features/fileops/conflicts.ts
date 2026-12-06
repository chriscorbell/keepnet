import type { ConflictMode, FileEntry, ItemResult } from '../../proto/generated'
import type { ConflictChoiceMode, ConflictInfo, ConflictResolver } from './conflictTypes'

export type ConflictPolicy = (info: ConflictInfo) => Promise<ConflictChoiceMode | 'cancel'>

/**
 * Wraps a resolver for one batch: once the user ticks "apply to all", later conflicts in the
 * batch get the same answer without asking. `cancel` stops the batch (and stays cancelled).
 */
export function createConflictPolicy(resolver: ConflictResolver): ConflictPolicy {
  let remembered: ConflictChoiceMode | null = null
  let cancelled = false
  return async (info) => {
    if (cancelled) return 'cancel'
    if (remembered) return remembered
    const choice = await resolver(info)
    if (choice.mode === 'cancel') {
      cancelled = true
      return 'cancel'
    }
    if (choice.applyToAll) remembered = choice.mode
    return choice.mode
  }
}

export interface RunOptions<T> {
  /**
   * Sends `items` with `mode` and answers with one result per item, in order. When the work was
   * cancelled part way, answer with only the results of the items that were handled (a shorter
   * array): the rest stay untouched.
   */
  send(items: T[], mode: ConflictMode): Promise<ItemResult[]>
  /** What the conflict dialog shows about the incoming item. */
  describe(item: T, existing: FileEntry): Omit<ConflictInfo, 'existing' | 'remaining'>
  policy: ConflictPolicy
  /** Called once per item with its final result (never for a conflict that is still being asked about). */
  onResult?(item: T, result: ItemResult): void
  /** Checked between steps: true stops the run. */
  isCancelled?(): boolean
}

export interface RunOutcome<T> {
  done: Array<{ item: T; result: ItemResult }>
  skipped: Array<{ item: T; result: ItemResult }>
  failed: Array<{ item: T; result: ItemResult }>
  /** Items nobody handled because the run was cancelled. */
  untouched: T[]
  cancelled: boolean
}

function conflictFailure(result: ItemResult): ItemResult {
  return {
    ...result,
    status: 'failed',
    error: { code: 'conflict', message: 'Something with that name already exists.' },
  }
}

/**
 * Runs a batch that may hit name conflicts. Everything goes out with `ask`; the items that came
 * back as conflicts are put to `policy` one by one, then re-sent grouped by the answer
 * (`skip` needs no request). A `cancel` answer stops everything: the answers given earlier in
 * the same pass aren't carried out and the remaining items are left untouched.
 */
export async function runWithConflicts<T>(items: readonly T[], opts: RunOptions<T>): Promise<RunOutcome<T>> {
  const outcome: RunOutcome<T> = { done: [], skipped: [], failed: [], untouched: [], cancelled: false }
  const stopped = () => opts.isCancelled?.() === true

  const record = (item: T, result: ItemResult) => {
    const bucket = result.status === 'done' ? outcome.done : result.status === 'skipped' ? outcome.skipped : outcome.failed
    bucket.push({ item, result })
    opts.onResult?.(item, result)
  }

  const cancel = (rest: readonly T[]) => {
    outcome.cancelled = true
    outcome.untouched.push(...rest)
  }

  // Pass 1: send everything and let the node report the conflicts.
  const first = await opts.send([...items], 'ask')
  const conflicts: Array<{ item: T; result: ItemResult; existing: FileEntry }> = []
  first.forEach((result, i) => {
    const item = items[i] as T
    if (result.status === 'conflict' && result.existing) conflicts.push({ item, result, existing: result.existing })
    else record(item, result.status === 'conflict' ? conflictFailure(result) : result)
  })
  if (first.length < items.length) cancel(items.slice(first.length))
  if (outcome.cancelled || stopped()) {
    if (!outcome.cancelled) cancel([])
    outcome.untouched.push(...conflicts.map((c) => c.item))
    return outcome
  }

  // Pass 2: ask about each conflict, then carry the answers out grouped by mode.
  const groups: Record<ConflictChoiceMode, Array<{ item: T; result: ItemResult; existing: FileEntry }>> = {
    replace: [],
    keep_both: [],
    skip: [],
  }
  for (const [i, c] of conflicts.entries()) {
    const info: ConflictInfo = { ...opts.describe(c.item, c.existing), existing: c.existing, remaining: conflicts.length - i - 1 }
    const answer = await opts.policy(info)
    if (answer === 'cancel' || stopped()) {
      cancel(conflicts.slice(i).map((x) => x.item))
      return outcome
    }
    groups[answer].push(c)
  }

  for (const c of groups.skip) record(c.item, { source: c.result.source, status: 'skipped', existing: c.existing })

  for (const mode of ['replace', 'keep_both'] as const) {
    const group = groups[mode]
    if (group.length === 0) continue
    if (outcome.cancelled || stopped()) {
      cancel(group.map((c) => c.item))
      continue
    }
    const results = await opts.send(group.map((c) => c.item), mode)
    results.forEach((result, i) => {
      const c = group[i] as (typeof group)[number]
      record(c.item, result.status === 'conflict' ? conflictFailure(result) : result)
    })
    if (results.length < group.length) cancel(group.slice(results.length).map((c) => c.item))
  }
  if (stopped()) outcome.cancelled = true
  return outcome
}
