/**
 * Turns whatever the browser gives us for dropped or picked files into a flat list of
 * `{relativePath, file}`. Folder structure is kept in `relativePath` (`photos/2024/a.jpg`).
 *
 * The shapes below are the parts of the File and Directory Entries API and the File System
 * Access API that we use, so tests can fake whole trees.
 */

export interface UploadItem {
  /** `/`-separated path starting at the dropped item's name. */
  relativePath: string
  file: File
}

export interface EntryLike {
  readonly isFile: boolean
  readonly isDirectory: boolean
  readonly name: string
  file?(success: (file: File) => void, failure?: (error: unknown) => void): void
  createReader?(): ReaderLike
}

export interface ReaderLike {
  readEntries(success: (entries: EntryLike[]) => void, failure?: (error: unknown) => void): void
}

export interface HandleLike {
  readonly kind: 'file' | 'directory'
  readonly name: string
  getFile?(): Promise<File>
  values?(): AsyncIterable<HandleLike>
}

/** How many sibling entries are opened at once, so a folder of 50,000 files doesn't open 50,000 at once. */
const CONCURRENCY = 64

/**
 * Reads every child of a directory. `readEntries` returns at most ~100 entries per call
 * (Chrome), so it must be called again until it returns an empty batch.
 */
export async function readAllEntries(dir: EntryLike): Promise<EntryLike[]> {
  const reader = dir.createReader?.()
  if (!reader) return []
  const all: EntryLike[] = []
  for (;;) {
    const batch = await new Promise<EntryLike[]>((resolve, reject) => reader.readEntries(resolve, reject))
    if (batch.length === 0) return all
    all.push(...batch)
  }
}

async function inBatches<T, R>(items: readonly T[], fn: (item: T) => Promise<R>): Promise<R[]> {
  const out: R[] = []
  for (let i = 0; i < items.length; i += CONCURRENCY) {
    out.push(...(await Promise.all(items.slice(i, i + CONCURRENCY).map(fn))))
  }
  return out
}

/** Walks an entry (file or folder) and returns every file under it. */
export async function walkEntry(entry: EntryLike, prefix = ''): Promise<UploadItem[]> {
  if (entry.isFile) {
    const file = await new Promise<File>((resolve, reject) => {
      if (!entry.file) return reject(new Error('Entry cannot be read'))
      entry.file(resolve, reject)
    })
    return [{ relativePath: prefix + entry.name, file }]
  }
  if (entry.isDirectory) {
    const children = await readAllEntries(entry)
    const nested = await inBatches(children, (child) => walkEntry(child, `${prefix}${entry.name}/`))
    return nested.flat()
  }
  return []
}

/** Same walk for File System Access API handles. */
export async function walkHandle(handle: HandleLike, prefix = ''): Promise<UploadItem[]> {
  if (handle.kind === 'file') {
    const file = await handle.getFile?.()
    return file ? [{ relativePath: prefix + handle.name, file }] : []
  }
  const out: UploadItem[] = []
  if (handle.values) {
    for await (const child of handle.values()) out.push(...(await walkHandle(child, `${prefix}${handle.name}/`)))
  }
  return out
}

/** Files from an `<input type="file">`, including `webkitdirectory` pickers. */
export function collectFromFileList(files: Iterable<File>): UploadItem[] {
  return Array.from(files, (file) => ({ relativePath: file.webkitRelativePath || file.name, file }))
}

type ItemLike = {
  kind: string
  getAsFile(): File | null
  webkitGetAsEntry?(): EntryLike | null
  getAsFileSystemHandle?(): Promise<HandleLike | null>
}

/**
 * Everything in a drop. Browsers invalidate a DataTransfer once the drop handler yields,
 * so every item is read into an entry or handle synchronously first, and only then walked.
 */
export async function collectFromDataTransfer(dt: DataTransfer): Promise<UploadItem[]> {
  const slots = Array.from(dt.items ?? [], (i) => i as unknown as ItemLike)
    .filter((item) => item.kind === 'file')
    .map((item) => {
      const entry = item.webkitGetAsEntry?.() ?? null
      return {
        entry,
        handle: entry ? null : (item.getAsFileSystemHandle?.() ?? null),
        file: item.getAsFile(),
      }
    })

  if (slots.length === 0) return collectFromFileList(Array.from(dt.files ?? []))

  const results = await Promise.all(
    slots.map(async ({ entry, handle, file }): Promise<UploadItem[]> => {
      if (entry) return walkEntry(entry)
      const resolved = await handle
      if (resolved) return walkHandle(resolved)
      return file ? [{ relativePath: file.name, file }] : []
    }),
  )
  return results.flat()
}
