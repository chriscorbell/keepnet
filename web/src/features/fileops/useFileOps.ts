// STUB (owner: W2a).
import type { FileEntry } from '../../proto/generated'

/**
 * File operations with everything around them: jobs in the transfer panel, the conflict dialog,
 * the "can't trash, delete permanently?" prompt, audit-friendly batching, change notifications
 * and plain error notices. Every method reports its own errors as notices; `mkdir` and `rename`
 * also reject (with an ApiError) so inline editors can stay open.
 */
export interface FileOps {
  /** Pastes the clipboard into `target` (cut = move, then clears the clipboard). */
  paste(target: { node: string; dir: string }): Promise<void>
  transfer(op: 'copy' | 'move', node: string, entries: readonly FileEntry[], destDir: string): Promise<void>
  /** Sends to the trash; offers permanent deletion for items that can't be trashed. */
  trash(node: string, entries: readonly FileEntry[]): Promise<void>
  mkdir(node: string, dir: string, name: string): Promise<FileEntry>
  rename(node: string, entry: FileEntry, newName: string): Promise<FileEntry>
}

export function useFileOps(): FileOps {
  const fail = () => Promise.reject(new Error('not implemented'))
  return { paste: fail, transfer: fail, trash: fail, mkdir: fail, rename: fail }
}
