import { describeError, isApiError } from '../../api/client'
import { joinPath } from '../../app/paths'
import { mkdir } from '../fileops/api'
import { notifyFolderChanged } from '../fileops/changes'
import type { ConflictResolver } from '../fileops/conflictTypes'
import type { TransferStore } from '../transfers/types'
import type { Collected } from './traverse'
import { startUpload } from './uploader'

export interface StartCollectedOptions {
  node: string
  /** Wire path of the destination folder. */
  dir: string
  collected: Collected
  store: TransferStore
  resolveConflict: ConflictResolver
  notices: { error(message: string): void }
}

/** Every folder to create for `paths` (empty folders), parents first, each once. */
export function foldersToCreate(paths: readonly string[]): string[] {
  const all = new Set<string>()
  for (const path of paths) {
    const parts = path.split('/').filter(Boolean)
    for (let i = 1; i <= parts.length; i++) all.add(parts.slice(0, i).join('/'))
  }
  return [...all].sort((a, b) => a.split('/').length - b.split('/').length || a.localeCompare(b))
}

/** "a.txt", "a.txt and b.txt" or "a.txt, b.txt and 3 more". */
function nameList(paths: readonly string[]): string {
  const shown = paths.slice(0, 3)
  const more = paths.length - shown.length
  if (more > 0) return `${shown.join(', ')} and ${more} more`
  return shown.length > 1 ? `${shown.slice(0, -1).join(', ')} and ${shown.at(-1)}` : (shown[0] ?? '')
}

async function createEmptyFolders(node: string, dir: string, emptyDirs: readonly string[], notices: StartCollectedOptions['notices']) {
  let failure: unknown = null
  for (const rel of foldersToCreate(emptyDirs)) {
    try {
      await mkdir(node, { path: joinPath(dir, rel) })
    } catch (e) {
      // A folder that is already there is what we wanted.
      if (!(isApiError(e) && e.code === 'conflict')) failure ??= e
    }
  }
  notifyFolderChanged(node, dir)
  if (failure) notices.error(`Couldn't create the empty folders. ${describeError(failure)}`)
}

/**
 * Starts what a drop or pick holds: one upload job for the files, plus the folders that have
 * nothing in them (which have no file to carry them) and a notice for what couldn't be read.
 */
export function startCollected(opts: StartCollectedOptions): void {
  const { node, dir, collected, store, resolveConflict, notices } = opts
  if (collected.skipped.length > 0) {
    const n = collected.skipped.length
    notices.error(`Couldn't read ${n === 1 ? 'this item' : `${n} items`}, so ${n === 1 ? 'it was' : 'they were'} not uploaded: ${nameList(collected.skipped)}.`)
  }
  if (collected.emptyDirs.length > 0) void createEmptyFolders(node, dir, collected.emptyDirs, notices)
  if (collected.items.length > 0) startUpload({ node, dir, items: collected.items, store, resolveConflict })
}
