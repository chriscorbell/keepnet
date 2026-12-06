import { useMemo, useSyncExternalStore } from 'react'
import type { FileEntry, NodeSummary } from '../../proto/generated'
import { getServerJobs, serverJobsLoaded, subscribeServerJobs } from '../transfers/server'
import { crossNodeBlockReason } from './permissions'

export interface ClipboardState {
  mode: 'copy' | 'cut'
  node: string
  sourceDir: string
  items: readonly FileEntry[]
  /**
   * Set while a cut is being moved to another node by the hub: `job` is the hub's job once it has
   * one (`null` while the request is out). The cut is spent only once that job is done; until then
   * it can't be pasted again.
   */
  moving?: { job: string | null }
}

export type PasteDecision = { ok: true; op: 'copy' | 'move' } | { ok: false; reason: string }

/** Whether `dir` is `folder` or inside it (wire paths, whole segments). */
export function isInsideOrSame(dir: string, folder: string): boolean {
  const base = folder.replace(/\/+$/, '')
  return dir === folder || dir === base || dir.startsWith(`${base}/`)
}

/**
 * Whether the clipboard can be pasted into `target`, and as what. Within a node a copy copies
 * and a cut moves; across nodes (`nodes` says what each can do) a copy is a verified copy and a
 * cut a verified move, both run by the hub.
 */
export function pasteDecision(
  clip: ClipboardState | null,
  target: { node: string; dir: string },
  nodes: readonly NodeSummary[],
): PasteDecision {
  if (!clip || clip.items.length === 0) return { ok: false, reason: 'Nothing to paste.' }
  if (clip.moving) return { ok: false, reason: 'These items are already being moved. Wait for the move to finish.' }
  const op = clip.mode === 'cut' ? 'move' : 'copy'
  if (clip.node !== target.node) {
    const reason = crossNodeBlockReason(
      nodes.find((n) => n.name === clip.node),
      nodes.find((n) => n.name === target.node),
      target.dir,
      clip.items,
      op,
    )
    return reason ? { ok: false, reason } : { ok: true, op }
  }
  if (clip.items.some((e) => e.kind === 'dir' && isInsideOrSame(target.dir, e.path))) {
    return { ok: false, reason: "A folder can't be pasted into itself." }
  }
  if (clip.mode === 'cut' && target.dir === clip.sourceDir) return { ok: false, reason: "They're already in this folder." }
  return { ok: true, op }
}

export interface Clipboard {
  clip: ClipboardState | null
  copy(node: string, sourceDir: string, items: readonly FileEntry[]): void
  cut(node: string, sourceDir: string, items: readonly FileEntry[]): void
  clear(): void
}

// One clipboard for the whole app: it survives navigating between folders.
let current: ClipboardState | null = null
const listeners = new Set<() => void>()

function set(next: ClipboardState | null): void {
  current = next
  for (const l of [...listeners]) l()
}

const subscribe = (l: () => void) => {
  listeners.add(l)
  return () => {
    listeners.delete(l)
  }
}

/** The clipboard right now (for code that isn't a component). */
export function getClipboard(): ClipboardState | null {
  return current
}

export function copyToClipboard(node: string, sourceDir: string, items: readonly FileEntry[]): void {
  set(items.length === 0 ? null : { mode: 'copy', node, sourceDir, items: [...items] })
}

export function cutToClipboard(node: string, sourceDir: string, items: readonly FileEntry[]): void {
  set(items.length === 0 ? null : { mode: 'cut', node, sourceDir, items: [...items] })
}

export function clearClipboard(): void {
  if (current) set(null)
}

/**
 * A cut is about to be pasted onto another node: marks it as moving, so a second paste (a double
 * click, say) can't start the same move again. Returns the marked clipboard, or `null` when
 * `clip` is no longer what the clipboard holds.
 */
export function holdForMove(clip: ClipboardState): ClipboardState | null {
  if (current !== clip) return null
  const held: ClipboardState = { ...clip, moving: { job: null } }
  set(held)
  return held
}

/** The hub didn't take the move: the cut can be pasted again. */
export function releaseMove(held: ClipboardState): void {
  if (current === held) set(withoutMove(held))
}

function withoutMove(clip: ClipboardState): ClipboardState {
  const rest = { ...clip }
  delete rest.moving
  return rest
}

/**
 * The hub took the move (job `jobId`): keeps the cut on the clipboard until the job ends. Done
 * spends the cut; failed or cancelled (or a job that vanished from the list) hands it back, so the
 * user can paste it again. Does nothing when the clipboard is no longer `held` (the user copied
 * something else meanwhile).
 */
export function followMove(held: ClipboardState, jobId: string): void {
  if (current !== held) return
  const following: ClipboardState = { ...held, moving: { job: jobId } }
  set(following)
  let stop: (() => void) | null = null
  const check = () => {
    if (current !== following) {
      // Replaced or cleared by the user: nothing left to settle.
      stop?.()
      return
    }
    const job = getServerJobs().find((j) => j.id === jobId)
    // Still going (or the list isn't loaded yet, so it can't say).
    if (job ? job.state !== 'done' && job.state !== 'failed' && job.state !== 'cancelled' : !serverJobsLoaded()) return
    stop?.()
    if (job?.state === 'done') {
      set(null)
      return
    }
    // Items the job already copied are spent even when the job as a whole failed or was
    // cancelled: pasting them again would copy them twice. The rest go back to the user.
    const spent = new Set(job?.items.filter((i) => i.status === 'done').map((i) => i.source) ?? [])
    const left = following.items.filter((e) => !spent.has(e.path))
    set(left.length === 0 ? null : { ...withoutMove(following), items: left })
  }
  stop = subscribeServerJobs(check)
  check()
}

/** The app-wide Keepnet clipboard (not the system clipboard). */
export function useClipboard(): Clipboard {
  const clip = useSyncExternalStore(subscribe, getClipboard, getClipboard)
  return useMemo(() => ({ clip, copy: copyToClipboard, cut: cutToClipboard, clear: clearClipboard }), [clip])
}
