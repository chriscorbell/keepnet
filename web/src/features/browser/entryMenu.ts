import type { EntryKind } from '../../proto/generated'
import { forcesDownload } from './mime'

/** What the per-entry actions menu offers. The labels are what screen readers and tests see. */
export type EntryAction = 'open' | 'quickLook' | 'download' | 'select' | 'rename' | 'copyTo' | 'moveTo' | 'trash'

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
export function entryMenuItems(kind: EntryKind, reasons: EntryMenuReasons, name = ''): EntryMenuItem[] {
  const item = (action: EntryAction, label: string, reason: string | null, danger = false): EntryMenuItem => ({
    action,
    label,
    reason,
    ...(danger ? { danger } : {}),
  })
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
