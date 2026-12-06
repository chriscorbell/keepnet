/**
 * Folder actions asked for from outside the folder view: the sidebar's "+ New" menu, a keyboard
 * shortcut held by the shell. The folder view on screen registers a handler; with none (Home,
 * Trash), `folderActionTarget()` is null and the caller shows its items as unavailable.
 */
import { useSyncExternalStore } from 'react'

export type FolderAction = 'newFolder' | 'newFile' | 'uploadFiles' | 'uploadFolder'

export interface FolderActionTarget {
  node: string
  path: string
  /** Why nothing can be created here (offline, read-only); null when it can. */
  writeReason: string | null
  run: (action: FolderAction) => void
}

let target: FolderActionTarget | null = null
const listeners = new Set<() => void>()

/** Registers the folder on screen; returns the unregister function. */
export function setFolderActionTarget(next: FolderActionTarget): () => void {
  target = next
  listeners.forEach((l) => l())
  return () => {
    if (target === next) {
      target = null
      listeners.forEach((l) => l())
    }
  }
}

export function folderActionTarget(): FolderActionTarget | null {
  return target
}

export function useFolderActionTarget(): FolderActionTarget | null {
  return useSyncExternalStore(
    (cb) => {
      listeners.add(cb)
      return () => listeners.delete(cb)
    },
    () => target,
    () => target,
  )
}
