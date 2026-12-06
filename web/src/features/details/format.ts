import { CATEGORY_LABEL } from '../../app/format'
import type { FileEntry, MediaInfo } from '../../proto/generated'

/**
 * Unix permission bits as `rw-r--r--`. The setuid, setgid and sticky bits show as `s`/`S` and
 * `t`/`T`, as `ls -l` prints them.
 */
export function formatMode(mode: number): string {
  const bits = mode & 0o7777
  const triple = (shift: number, special: boolean, on: string) => {
    const r = bits & (4 << shift) ? 'r' : '-'
    const w = bits & (2 << shift) ? 'w' : '-'
    const x = bits & (1 << shift)
    const last = special ? (x ? on : on.toUpperCase()) : x ? 'x' : '-'
    return r + w + last
  }
  return triple(6, (bits & 0o4000) !== 0, 's') + triple(3, (bits & 0o2000) !== 0, 's') + triple(0, (bits & 0o1000) !== 0, 't')
}

/** The octal form of permission bits: `420` -> `644`. */
export function formatOctal(mode: number): string {
  return (mode & 0o7777).toString(8).padStart(3, '0')
}

/** `65_000` -> `1:05`, `3_723_000` -> `1:02:03`. */
export function formatDuration(ms: number): string {
  if (!Number.isFinite(ms) || ms < 0) return '—'
  const total = Math.round(ms / 1000)
  const h = Math.floor(total / 3600)
  const m = Math.floor((total % 3600) / 60)
  const s = total % 60
  const two = (n: number) => String(n).padStart(2, '0')
  return h > 0 ? `${h}:${two(m)}:${two(s)}` : `${m}:${two(s)}`
}

/** `1920 × 1080`, or null when either side is missing or zero. */
export function formatDimensions(width: number | undefined, height: number | undefined): string | null {
  return width && height ? `${width} × ${height}` : null
}

/** The codecs a probe found, like `h264, aac`; null when it found none. */
export function formatCodecs(media: Pick<MediaInfo, 'video_codec' | 'audio_codec'>): string | null {
  const names = [media.video_codec, media.audio_codec].filter((c): c is string => !!c)
  return names.length > 0 ? names.join(', ') : null
}

/** What an entry is, in words: `Folder`, `PNG image`, `PDF document`, `Special file`. */
export function typeLabel(entry: Pick<FileEntry, 'kind' | 'category' | 'name' | 'is_symlink'>): string {
  const link = entry.is_symlink ? ' (link)' : ''
  if (entry.kind === 'dir') return `Folder${link}`
  if (entry.kind === 'other') return `Special file${link}`
  const dot = entry.name.lastIndexOf('.')
  const ext = dot > 0 ? entry.name.slice(dot + 1).toUpperCase() : ''
  const word = entry.category === 'other' ? 'file' : CATEGORY_LABEL[entry.category].toLowerCase()
  return `${ext ? `${ext} ${word}` : word.charAt(0).toUpperCase() + word.slice(1)}${link}`
}

export interface SelectionTotals {
  files: number
  folders: number
  /** The files' sizes added up; a folder counts as nothing (its size isn't known). */
  bytes: number
}

export function selectionTotals(entries: readonly Pick<FileEntry, 'kind' | 'size'>[]): SelectionTotals {
  let files = 0
  let folders = 0
  let bytes = 0
  for (const e of entries) {
    if (e.kind === 'dir') folders++
    else {
      files++
      bytes += e.size
    }
  }
  return { files, folders, bytes }
}

const plural = (n: number, one: string, many: string) => `${n.toLocaleString()} ${n === 1 ? one : many}`

/** `3 files, 2 folders`; a missing kind is left out. */
export function describeCounts(t: Pick<SelectionTotals, 'files' | 'folders'>): string {
  return [t.files > 0 ? plural(t.files, 'file', 'files') : '', t.folders > 0 ? plural(t.folders, 'folder', 'folders') : ''].filter(Boolean).join(', ')
}

export const itemCountLabel = (n: number): string => plural(n, 'item', 'items')
