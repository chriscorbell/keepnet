import { absoluteUrl, rawHref } from '../../api/urls'
import type { EntryKind } from '../../proto/generated'
import { mimeFromName } from './mime'
import { planZip, type ZipFolder } from './zipPlan'

export interface DragEntry {
  name: string
  path: string
  kind: EntryKind
}

export interface DragPayload {
  /** `file`: one file's bytes. `zip`: a streamed zip (a folder, or several items). */
  kind: 'file' | 'zip'
  /** The name the OS saves the drop under. */
  fileName: string
  mime: string
  /** Absolute URL of the bytes. */
  url: string
  /** The selection is too big for one zip URL: there is nothing to drag (`url` and `downloadUrl` are empty). */
  tooLarge?: boolean
  /** Value for the `DownloadURL` drag type: `<mime>:<file name>:<url>`. */
  downloadUrl: string
}

/** `:` splits the DownloadURL fields, and path separators can't be in a file name. */
export function safeDragName(name: string): string {
  const cleaned = Array.from(name, (c) => (c === ':' || c === '/' || c === '\\' || c.charCodeAt(0) < 32 ? '_' : c))
    .join('')
    .trim()
  return cleaned === '' ? 'download' : cleaned
}

/**
 * Items a drag carries: the whole selection when the dragged row is part of a
 * multi-selection, otherwise just the dragged row.
 */
export function dragItems(dragged: DragEntry, selected: readonly DragEntry[]): DragEntry[] {
  const inSelection = selected.some((e) => e.path === dragged.path)
  return inSelection && selected.length > 1 ? [...selected] : [dragged]
}

/**
 * Builds what a drag-out to the desktop needs. Chromium allows one file per drag, so a
 * folder or a multi-selection goes out as a zip.
 */
export function buildDragPayload(opts: {
  origin: string
  node: string
  dragged: DragEntry
  selected: readonly DragEntry[]
  /** The folder on screen; dragging all of its entries zips the folder itself. */
  folder?: ZipFolder
}): DragPayload {
  const { origin, node, dragged } = opts
  const items = dragItems(dragged, opts.selected)
  const asZip = items.length > 1 || dragged.kind === 'dir'

  if (asZip) {
    const plan = planZip(node, items, opts.folder)
    if (!plan.ok) return { kind: 'zip', fileName: '', mime: 'application/zip', url: '', downloadUrl: '', tooLarge: true }
    const url = absoluteUrl(plan.href, origin)
    const fileName = safeDragName(plan.name)
    return { kind: 'zip', fileName, mime: 'application/zip', url, downloadUrl: `application/zip:${fileName}:${url}` }
  }

  const url = absoluteUrl(rawHref(node, dragged.path, { download: true }), origin)
  const fileName = safeDragName(dragged.name)
  const mime = mimeFromName(dragged.name)
  return { kind: 'file', fileName, mime, url, downloadUrl: `${mime}:${fileName}:${url}` }
}

/** Writes the payload into a drag event's DataTransfer. */
export function applyDragPayload(dt: DataTransfer, payload: DragPayload): void {
  dt.setData('DownloadURL', payload.downloadUrl)
  dt.setData('text/uri-list', payload.url)
  dt.setData('text/plain', payload.url)
}
