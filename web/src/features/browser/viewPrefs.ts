/**
 * The view settings of a folder: sort and list/grid. They live in the owner's preferences
 * (`app/prefs.ts`), so they follow the owner across devices; this file holds the rules that turn
 * preferences and a listing into what is on screen.
 */
import { getPrefs, setFolderView, updatePrefs, folderViewOf } from '../../app/prefs'
import type { FileEntry, PrefView, Prefs } from '../../proto/generated'
import { DEFAULT_SORT, type SortState } from './sort'

export type ViewMode = PrefView

/** A folder opens as a grid when it has at least this many entries and most of them are pictures or videos. */
export const AUTO_GRID_MIN_ENTRIES = 4
export const AUTO_GRID_MEDIA_SHARE = 0.6

/**
 * The view a folder gets when nothing was chosen for it or for all folders: a grid when it has at
 * least {@link AUTO_GRID_MIN_ENTRIES} entries and at least {@link AUTO_GRID_MEDIA_SHARE} of them
 * (folders count as entries) are images or videos, otherwise a list. Pass the entries as listed;
 * hidden ones are left out, so a stray `.DS_Store` never changes the answer.
 */
export function automaticView(entries: readonly Pick<FileEntry, 'category' | 'name' | 'hidden'>[]): ViewMode {
  const shown = entries.filter((e) => e.hidden !== true && !e.name.startsWith('.'))
  if (shown.length < AUTO_GRID_MIN_ENTRIES) return 'list'
  const media = shown.filter((e) => e.category === 'image' || e.category === 'video').length
  // Compare in integers: 3 of 5 is exactly 60%.
  return media * 100 >= shown.length * AUTO_GRID_MEDIA_SHARE * 100 ? 'grid' : 'list'
}

/** What a folder shows: its own remembered view, else the default view, else `automatic`. */
export function resolveView(prefs: Prefs, nodeId: string, path: string, automatic: ViewMode): ViewMode {
  return folderViewOf(prefs, nodeId, path) ?? prefs.default_view ?? automatic
}

/** Remembers the view the owner chose for one folder. */
export function chooseFolderView(nodeId: string, path: string, mode: ViewMode): void {
  setFolderView(nodeId, path, mode)
}

/** The default view for folders that have no remembered one; null goes back to automatic. */
export function chooseDefaultView(mode: ViewMode | null): void {
  updatePrefs({ default_view: mode })
}

/** The sort order: the owner's, or name ascending. */
export function sortOf(prefs: Pick<Prefs, 'sort'>): SortState {
  return prefs.sort ?? DEFAULT_SORT
}

/** Saves the sort order (the same for every folder). Name ascending is stored as "no choice". */
export function saveSort(sort: SortState): void {
  updatePrefs({ sort: sort.key === DEFAULT_SORT.key && sort.dir === DEFAULT_SORT.dir ? null : sort })
}

/** The current sort order, outside a component. */
export const currentSort = (): SortState => sortOf(getPrefs())
