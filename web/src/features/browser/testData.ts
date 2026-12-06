import type { EntryKind, FileCategory, FileEntry } from '../../proto/generated'

export function entry(name: string, extra: Partial<FileEntry> = {}, dir = '/d'): FileEntry {
  const kind: EntryKind = extra.kind ?? 'file'
  const category: FileCategory = extra.category ?? (kind === 'dir' ? 'folder' : 'other')
  return { name, path: `${dir}/${name}`, kind, category, size: 0, ...extra }
}

export const folder = (name: string, extra: Partial<FileEntry> = {}, dir = '/d') =>
  entry(name, { kind: 'dir', category: 'folder', ...extra }, dir)
