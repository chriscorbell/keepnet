import { readStorage, writeStorage } from '../../app/storage'
import { DEFAULT_SORT, type SortDir, type SortKey, type SortState } from './sort'

export type ViewMode = 'list' | 'grid'

export const viewKey = (node: string, path: string) => `keepnet:view:${node}:${path}`
const SORT_KEY = 'keepnet:sort'

/** The view mode remembered for one folder (list by default). */
export function getViewMode(node: string, path: string): ViewMode {
  return readStorage(viewKey(node, path)) === 'grid' ? 'grid' : 'list'
}

export function setViewMode(node: string, path: string, mode: ViewMode): void {
  writeStorage(viewKey(node, path), mode)
}

const KEYS: readonly SortKey[] = ['name', 'size', 'mtime', 'kind']
const DIRS: readonly SortDir[] = ['asc', 'desc']

/** The global sort order. */
export function loadSort(): SortState {
  try {
    const parsed = JSON.parse(readStorage(SORT_KEY) ?? 'null') as Partial<SortState> | null
    if (parsed && KEYS.includes(parsed.key as SortKey) && DIRS.includes(parsed.dir as SortDir)) {
      return { key: parsed.key as SortKey, dir: parsed.dir as SortDir }
    }
  } catch {
    // Corrupt value: use the default.
  }
  return DEFAULT_SORT
}

export function saveSort(sort: SortState): void {
  writeStorage(SORT_KEY, JSON.stringify(sort))
}
