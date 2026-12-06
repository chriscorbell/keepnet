/** Pure helpers for "Go to folder": turning typed text into a wire path, and suggesting subfolders. */
import { collator } from './sort'
import { isHidden } from './hidden'
import type { FileEntry } from '../../proto/generated'

/**
 * A wire path from what was typed: the leading `/` is optional, `\` counts as `/` (a pasted
 * Windows path), `.` and `..` segments are resolved, doubled and trailing slashes go, and a
 * leading `~` means `home` when the machine reports one, a UNC path becomes `/UNC/...` and a drive
 * letter is upper-cased. Anything else is taken as typed.
 */
export function normalizeGoToPath(input: string, home?: string | null): string {
  let text = input.trim().replace(/\\/g, '/')
  if (/^~(\/|$)/.test(text) && home) text = `${home}${text.slice(1)}`
  // A pasted UNC path (`\\server\share\x`) is `/UNC/server/share/x` on the wire. Only with
  // backslashes: a doubled `/` in a Unix path is just a typo.
  if (/^\\\\[^\\]/.test(input.trim())) text = `/UNC${text.slice(1)}`
  const out: string[] = []
  for (const segment of text.split('/')) {
    if (segment === '' || segment === '.') continue
    if (segment === '..') out.pop()
    else out.push(segment)
  }
  // Drive letters are upper case on the wire (`/C:/Users`).
  if (out[0] && /^[a-z]:$/i.test(out[0])) out[0] = out[0].toUpperCase()
  return '/' + out.join('/')
}

/**
 * Splits typed text at its last slash: the folder to list (`parent`, a wire path) and what has
 * been typed of the next name (`prefix`). "/home/al" gives "/home" and "al"; "/home/alice/"
 * gives "/home/alice" and "".
 */
export function splitForCompletion(input: string, home?: string | null): { parent: string; prefix: string } {
  const text = input.replace(/\\/g, '/')
  const cut = text.lastIndexOf('/')
  if (cut === -1) return { parent: normalizeGoToPath('/', home), prefix: text.trim() }
  return { parent: normalizeGoToPath(text.slice(0, cut + 1), home), prefix: text.slice(cut + 1) }
}

export const MAX_SUGGESTIONS = 50

/** Subfolders of a listing whose names start with `prefix`, in name order. Hidden ones only when shown or asked for with a dot. */
export function suggestFolders(entries: readonly FileEntry[], prefix: string, showHidden: boolean): FileEntry[] {
  const wanted = prefix.toLowerCase()
  const withHidden = showHidden || prefix.startsWith('.')
  return entries
    .filter((e) => e.kind === 'dir' && (withHidden || !isHidden(e)) && e.name.toLowerCase().startsWith(wanted))
    .sort((a, b) => collator.compare(a.name, b.name))
    .slice(0, MAX_SUGGESTIONS)
}

/** The text a suggestion puts in the field: the folder's path with a trailing slash, ready for the next segment. */
export function completionText(entry: Pick<FileEntry, 'path'>): string {
  return entry.path.endsWith('/') ? entry.path : `${entry.path}/`
}
