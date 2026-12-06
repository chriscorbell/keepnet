/** Pure helpers for naming: the default name of a new folder, and which part of a name rename selects. */

export const NEW_FOLDER_NAME = 'New folder'

/**
 * "New folder", or the first free "New folder (2)", "New folder (3)", ... among `existing` names.
 * Compared case-insensitively, so it also stays clear on case-insensitive volumes.
 */
export function newFolderName(existing: Iterable<string>): string {
  const taken = new Set<string>()
  for (const name of existing) taken.add(name.toLowerCase())
  if (!taken.has(NEW_FOLDER_NAME.toLowerCase())) return NEW_FOLDER_NAME
  for (let n = 2; ; n++) {
    const candidate = `${NEW_FOLDER_NAME} (${n})`
    if (!taken.has(candidate.toLowerCase())) return candidate
  }
}

/**
 * The part of a name that rename selects first: the stem, before the last dot. Folders, dotfiles
 * (".bashrc") and names without an extension are selected whole.
 */
export function stemRange(name: string, isDir: boolean): [number, number] {
  const dot = name.lastIndexOf('.')
  if (isDir || dot <= 0) return [0, name.length]
  return [0, dot]
}

/** Why `name` can't be used for a rename, or null when it's fine as far as the browser can tell. */
export function validateName(name: string, siblings: Iterable<string>, current: string): string | null {
  if (name.trim() === '') return "A name can't be empty."
  if (name === '.' || name === '..') return `"${name}" isn't a valid name.`
  if (/[/\\]/.test(name)) return "A name can't contain / or \\."
  if (name.includes('\0')) return "A name can't contain a null character."
  if (name === current) return null
  for (const s of siblings) if (s === name) return `"${name}" already exists here.`
  return null
}
