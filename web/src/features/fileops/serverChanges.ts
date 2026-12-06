import { parentPath } from '../../app/paths'
import type { TransferJob } from '../../proto/generated'
import type { Change } from './changes'

/**
 * Copies and moves between nodes run on the hub, so nothing in this tab knows when an item has
 * landed. This watches the hub's job list and tells the open folder views: the destination folder
 * when an item (or the whole job) finishes, and for a move the folder the item left. Returns a
 * function that stops it.
 */
export function startServerJobChanges(deps: {
  getJobs(): readonly TransferJob[]
  subscribe(listener: () => void): () => void
  publish(change: Change): void
  /** True once the list came from the hub (a poll answered), not only from this tab's own requests. */
  loaded(): boolean
}): () => void {
  /** Per job: the sources already reported as done, and the last state. */
  const seen = new Map<string, { done: Set<string>; state: string }>()
  /** Set after the first list from the hub was taken in: finished jobs in it are history. */
  let baselined = false

  const check = () => {
    const history = !baselined
    if (deps.loaded()) baselined = true
    const changes = new Map<string, Change>()
    const add = (c: Change) => changes.set(c.kind === 'trash' ? `t:${c.node}` : c.kind === 'node' ? `n:${c.node}` : `f:${c.node}:${c.dir}`, c)
    for (const job of deps.getJobs()) {
      const before = seen.get(job.id)
      const finished = job.state === 'done' || job.state === 'failed' || job.state === 'cancelled'
      if (before === undefined && finished && history) {
        // History (the first list after a reload): nothing changed just now. A job first seen
        // finished later (started and done elsewhere between two polls) did change things.
        seen.set(job.id, { done: new Set(job.items.filter((i) => i.status === 'done').map((i) => i.source)), state: job.state })
        continue
      }
      const done = new Set(job.items.filter((i) => i.status === 'done').map((i) => i.source))
      const fresh = job.items.filter((i) => i.status === 'done' && !before?.done.has(i.source))
      const finishedNow = before !== undefined && before.state !== job.state && finished
      if (fresh.length > 0 || finishedNow) add({ kind: 'folder', node: job.dest_node, dir: job.dest_dir })
      for (const item of fresh) {
        const isMove = job.kind === 'move'
        if (isMove) add({ kind: 'folder', node: job.source_node, dir: parentPath(item.source) })
        // The source went to its node's trash; a replaced entry went to the destination's.
        if (isMove && !item.source_kept) add({ kind: 'trash', node: job.source_node })
        if (item.conflict === 'replace') add({ kind: 'trash', node: job.dest_node })
        if (item.kind === 'dir') {
          add({ kind: 'node', node: job.dest_node })
          if (isMove) add({ kind: 'node', node: job.source_node })
        }
      }
      seen.set(job.id, { done, state: job.state })
    }
    for (const c of changes.values()) deps.publish(c)
  }

  const unsubscribe = deps.subscribe(check)
  check()
  return unsubscribe
}
