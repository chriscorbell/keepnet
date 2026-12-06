import { CATEGORY_LABEL } from '../../app/format'
import type { FileEntry } from '../../proto/generated'

export type SortKey = 'name' | 'size' | 'mtime' | 'kind'
export type SortDir = 'asc' | 'desc'
export interface SortState {
  key: SortKey
  dir: SortDir
}

export const DEFAULT_SORT: SortState = { key: 'name', dir: 'asc' }

export const collator = new Intl.Collator(undefined, { numeric: true, sensitivity: 'base' })

const isDir = (e: FileEntry) => e.kind === 'dir'

/**
 * Folders always come first, whatever the column or direction. Inside each group the
 * chosen column decides, and ties fall back to the natural name order (ascending).
 */
export function compareEntries(a: FileEntry, b: FileEntry, sort: SortState): number {
  const aDir = isDir(a)
  if (aDir !== isDir(b)) return aDir ? -1 : 1

  const factor = sort.dir === 'asc' ? 1 : -1
  let primary = 0
  switch (sort.key) {
    case 'name':
      primary = collator.compare(a.name, b.name)
      break
    case 'size':
      primary = aDir ? 0 : a.size - b.size
      break
    case 'mtime':
      primary = (a.mtime_ms ?? 0) - (b.mtime_ms ?? 0)
      break
    case 'kind':
      primary = collator.compare(CATEGORY_LABEL[a.category], CATEGORY_LABEL[b.category])
      break
  }
  if (primary !== 0) return primary * factor
  return collator.compare(a.name, b.name) || (a.name < b.name ? -1 : a.name > b.name ? 1 : 0)
}

/** Returns a sorted copy. */
export function sortEntries(entries: readonly FileEntry[], sort: SortState): FileEntry[] {
  return [...entries].sort((a, b) => compareEntries(a, b, sort))
}

/** Clicking the active column flips the direction; a new column starts ascending. */
export function toggleSort(current: SortState, key: SortKey): SortState {
  if (current.key === key) return { key, dir: current.dir === 'asc' ? 'desc' : 'asc' }
  return { key, dir: 'asc' }
}
