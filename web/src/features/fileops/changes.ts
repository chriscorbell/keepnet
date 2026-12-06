/**
 * A tiny in-page event bus: "something under this folder changed, reload it". Uploads, file
 * operations and trash actions publish; open folder views and the trash view subscribe.
 * (The hub's index catches up on its own; this is only for what's on screen.)
 */
import { useEffect, useEffectEvent } from 'react'

export type Change =
  /** A folder's direct children changed. */
  | { kind: 'folder'; node: string; dir: string }
  /** Something on the node changed in a way that touches many folders (a moved tree). */
  | { kind: 'node'; node: string }
  /** A node's trash changed. */
  | { kind: 'trash'; node: string }

type Listener = (change: Change) => void
const listeners = new Set<Listener>()

export function publishChange(change: Change): void {
  for (const l of [...listeners]) l(change)
}

/** Shorthand: the folder `dir` on `node` changed. */
export function notifyFolderChanged(node: string, dir: string): void {
  publishChange({ kind: 'folder', node, dir })
}

export function notifyTrashChanged(node: string): void {
  publishChange({ kind: 'trash', node })
}

export function subscribeChanges(listener: Listener): () => void {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

/** Calls `onChange` (latest version) whenever `matches` says a change is relevant. */
export function useChanges(matches: (change: Change) => boolean, onChange: (change: Change) => void): void {
  const relevant = useEffectEvent(matches)
  const fire = useEffectEvent(onChange)
  useEffect(() => subscribeChanges((c) => relevant(c) && fire(c)), [])
}

/** Reload hook for a folder view: fires for that folder and for whole-node changes. */
export function useFolderChanged(node: string, dir: string, onChange: () => void): void {
  useChanges(
    (c) => (c.kind === 'folder' && c.node === node && c.dir === dir) || (c.kind === 'node' && c.node === node),
    onChange,
  )
}
