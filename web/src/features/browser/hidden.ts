import type { FileEntry } from '../../proto/generated'

/** Hidden files: the agent's hidden flag (a Windows attribute, a Unix dotfile) or a name that starts with a dot. */
export function isHidden(entry: Pick<FileEntry, 'name' | 'hidden'>): boolean {
  return entry.hidden === true || entry.name.startsWith('.')
}

/** The entries to show: all of them with `showHidden`, otherwise without the hidden ones. */
export function visibleEntries<T extends Pick<FileEntry, 'name' | 'hidden'>>(entries: readonly T[], showHidden: boolean): readonly T[] {
  return showHidden ? entries : entries.filter((e) => !isHidden(e))
}
