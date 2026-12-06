/** Pure helpers for the New file flow: the default name and which part of it starts selected. */
import { stemRange } from './newFolder'

export const NEW_FILE_STEM = 'Untitled'
export const NEW_FILE_EXT = '.txt'
export const NEW_FILE_NAME = `${NEW_FILE_STEM}${NEW_FILE_EXT}`

/**
 * "Untitled.txt", or the first free "Untitled 2.txt", "Untitled 3.txt", ... among `existing`
 * names. Compared case-insensitively, so it also stays clear on case-insensitive volumes.
 */
export function newFileName(existing: Iterable<string>): string {
  const taken = new Set<string>()
  for (const name of existing) taken.add(name.toLowerCase())
  if (!taken.has(NEW_FILE_NAME.toLowerCase())) return NEW_FILE_NAME
  for (let n = 2; ; n++) {
    const candidate = `${NEW_FILE_STEM} ${n}${NEW_FILE_EXT}`
    if (!taken.has(candidate.toLowerCase())) return candidate
  }
}

/** The part of the name that starts selected, so typing replaces the stem and keeps the extension. */
export function newFileSelection(name: string): [number, number] {
  return stemRange(name, false)
}
