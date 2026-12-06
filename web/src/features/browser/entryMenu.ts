import type { EntryKind } from '../../proto/generated'
import { forcesDownload } from './mime'

/**
 * What the actions menu offers. The labels are what screen readers and tests see. The last four
 * are the folder's own actions, in the menu a right-click on empty space opens.
 */
export type EntryAction =
  | 'open'
  | 'quickLook'
  | 'download'
  | 'select'
  | 'rename'
  | 'copyTo'
  | 'moveTo'
  | 'trash'
  | 'newFolder'
  | 'uploadFiles'
  | 'uploadFolder'
  | 'paste'

export interface EntryMenuItem {
  action: EntryAction
  label: string
  /** Why the item can't be used right now; null when it can. Shown under the label. */
  reason: string | null
  danger?: boolean
}

/** Why each kind of action is unavailable at the moment (the node is offline, a path is read-only). */
export interface EntryMenuReasons {
  /** Downloads and opening the raw file need the node online. */
  download: string | null
  /** Rename, move and trash change the entry. */
  change: string | null
  /** Copying only reads the source. */
  copy: string | null
}

/**
 * The items of the actions menu for one entry. Folders open and download as a zip; files open in
 * a tab, preview, and download; anything else (sockets, devices) can only be renamed or trashed.
 * A file the hub never shows in a tab (HTML, SVG and other types that can run script are always
 * sent as a download) has no Open: it would only open an empty tab; Download says what happens.
 */
const item = (action: EntryAction, label: string, reason: string | null, danger = false): EntryMenuItem => ({
  action,
  label,
  reason,
  ...(danger ? { danger } : {}),
})

export function entryMenuItems(kind: EntryKind, reasons: EntryMenuReasons, name = ''): EntryMenuItem[] {
  const tail = [
    item('rename', 'Rename', reasons.change),
    item('copyTo', 'Copy to…', reasons.copy),
    item('moveTo', 'Move to…', reasons.change),
    item('trash', 'Move to trash', reasons.change, true),
  ]
  if (kind === 'dir') {
    return [item('open', 'Open', null), item('download', 'Download', reasons.download), item('select', 'Select', null), ...tail]
  }
  if (kind === 'file') {
    return [
      ...(forcesDownload(name) ? [] : [item('open', 'Open', reasons.download)]),
      item('quickLook', 'Quick look', null),
      item('download', 'Download', reasons.download),
      item('select', 'Select', null),
      ...tail,
    ]
  }
  return [item('select', 'Select', null), tail[0]!, tail[3]!]
}

/**
 * The menu a right-click inside a selection of several items opens: only what applies to all of
 * them at once (no Open, Quick look or Rename). The download is one zip.
 */
export function selectionMenuItems(reasons: EntryMenuReasons): EntryMenuItem[] {
  return [
    item('download', 'Download as zip', reasons.download),
    item('copyTo', 'Copy to…', reasons.copy),
    item('moveTo', 'Move to…', reasons.change),
    item('trash', 'Move to trash', reasons.change, true),
  ]
}

/**
 * The menu a right-click on empty space in a folder opens: the folder's own actions. Paste is
 * there only when something was cut or copied.
 */
export function folderMenuItems(reasons: { write: string | null; paste: string | null }, canPaste: boolean): EntryMenuItem[] {
  return [
    item('newFolder', 'New folder', reasons.write),
    item('uploadFiles', 'Upload files…', reasons.write),
    item('uploadFolder', 'Upload folder…', reasons.write),
    ...(canPaste ? [item('paste', 'Paste', reasons.paste)] : []),
  ]
}
