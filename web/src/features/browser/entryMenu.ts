import type { EntryKind } from '../../proto/generated'
import { forcesDownload } from './mime'

/**
 * What the actions menu offers. The labels are what screen readers and tests see. The last four
 * are the folder's own actions, in the menu a right-click on empty space opens.
 */
export type EntryAction =
  | 'open'
  | 'quickLook'
  | 'showInFolder'
  | 'details'
  | 'star'
  | 'download'
  | 'select'
  | 'rename'
  | 'copyTo'
  | 'moveTo'
  | 'trash'
  | 'newFolder'
  | 'newFile'
  | 'uploadFiles'
  | 'uploadFolder'
  | 'paste'
  | 'setStartFolder'
  | 'resetStartFolder'
  // The view options menu:
  | 'toggleHidden'
  | 'defaultViewAuto'
  | 'defaultViewList'
  | 'defaultViewGrid'
  | 'goToFolder'

export interface EntryMenuItem {
  action: EntryAction
  label: string
  /** Why the item can't be used right now; null when it can. Shown under the label. */
  reason: string | null
  danger?: boolean
  /** An id for tests and for code that has to find the item. */
  testId?: string
  /** The item is a switch (`checkbox`) or one of a set (`radio`); `checked` says whether it is on. */
  role?: 'checkbox' | 'radio'
  checked?: boolean
  /** The keyboard shortcut, shown at the end of the row. */
  shortcut?: string
  /** A rule above the item, and a heading naming the group that starts here. */
  separatorBefore?: boolean
  heading?: string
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
const item = (action: EntryAction, label: string, reason: string | null, danger = false, extra: Partial<EntryMenuItem> = {}): EntryMenuItem => ({
  action,
  label,
  reason,
  ...(danger ? { danger } : {}),
  ...extra,
})

/** "Star" or, when it already is, "Remove from Starred". */
function starItem(starred: boolean): EntryMenuItem {
  return item('star', starred ? 'Remove from Starred' : 'Star', null, false, { testId: 'action-star' })
}

export function entryMenuItems(
  kind: EntryKind,
  reasons: EntryMenuReasons,
  name = '',
  opts: { details?: boolean; starred?: boolean } = {},
): EntryMenuItem[] {
  const tail = [
    item('rename', 'Rename', reasons.change),
    item('copyTo', 'Copy to…', reasons.copy),
    item('moveTo', 'Move to…', reasons.change),
    item('trash', 'Move to trash', reasons.change, true),
  ]
  // On a phone the Details pane has no room beside the list: the menu opens it as a sheet.
  const details = opts.details ? [item('details', 'Details', null, false, { testId: 'action-details' })] : []
  if (kind === 'dir') {
    return [
      item('open', 'Open', null),
      item('download', 'Download', reasons.download),
      ...details,
      item('select', 'Select', null),
      starItem(opts.starred ?? false),
      ...tail,
    ]
  }
  if (kind === 'file') {
    return [
      ...(forcesDownload(name) ? [] : [item('open', 'Open', reasons.download)]),
      item('quickLook', 'Quick look', null),
      item('download', 'Download', reasons.download),
      ...details,
      item('select', 'Select', null),
      starItem(opts.starred ?? false),
      ...tail,
    ]
  }
  return [...details, item('select', 'Select', null), tail[0]!, tail[3]!]
}

/**
 * The "⋯" menu of the viewer: the file's row menu without what is already on screen (Quick look,
 * Select, and Open, which is the header's "Open in a new tab"; Details is the viewer's own button, and its sheet on a phone is added by the viewer).
 */
export function viewerMenuItems(reasons: EntryMenuReasons, name: string, starred = false): EntryMenuItem[] {
  return entryMenuItems('file', reasons, name, { starred }).filter((i) => i.action !== 'quickLook' && i.action !== 'select' && i.action !== 'open')
}

/** What the selection menu needs to know about Starred: whether anything in it can be starred, and whether all of it is. */
export interface SelectionStars {
  starrable: boolean
  allStarred: boolean
}

/**
 * The menu a right-click inside a selection of several items opens: only what applies to all of
 * them at once (no Open, Quick look or Rename). The download is one zip.
 */
export function selectionMenuItems(reasons: EntryMenuReasons, stars: SelectionStars = { starrable: true, allStarred: false }): EntryMenuItem[] {
  return [
    item('download', 'Download as zip', reasons.download),
    item('star', stars.allStarred ? 'Remove from Starred' : 'Add to Starred', stars.starrable ? null : "Sockets and devices can't be starred.", false, {
      testId: 'action-star',
    }),
    item('copyTo', 'Copy to…', reasons.copy),
    item('moveTo', 'Move to…', reasons.change),
    item('trash', 'Move to trash', reasons.change, true),
  ]
}

/** Whether the folder on screen is the one its machine opens at, for the "Set as start folder" item. */
export type StartFolderItem = 'set' | 'reset' | null

/**
 * The menu a right-click on empty space in a folder opens: the folder's own actions. Paste is
 * there only when something was cut or copied; the last item makes this folder the one its
 * machine opens at, or (when it already is) puts the default back.
 */
export function folderMenuItems(
  reasons: { write: string | null; paste: string | null },
  canPaste: boolean,
  startFolder: StartFolderItem = null,
): EntryMenuItem[] {
  return [
    item('newFolder', 'New folder', reasons.write),
    item('newFile', 'New file', reasons.write),
    item('uploadFiles', 'Upload files…', reasons.write),
    item('uploadFolder', 'Upload folder…', reasons.write),
    ...(canPaste ? [item('paste', 'Paste', reasons.paste)] : []),
    ...(startFolder === 'set' ? [item('setStartFolder', 'Set as start folder', null, false, { separatorBefore: true })] : []),
    ...(startFolder === 'reset' ? [item('resetStartFolder', 'Reset start folder', null, false, { separatorBefore: true })] : []),
  ]
}

/** Why the "+ New" menu has nothing to offer when no folder is on screen. */
export const NO_FOLDER_REASON = 'Open a folder first'

/** The "+ New" menu: the same four creations the folder menu has, each off with the reason the folder gives (or `NO_FOLDER_REASON`). */
export function newMenuItems(reason: string | null): EntryMenuItem[] {
  return [
    item('newFolder', 'New folder', reason, false, { testId: 'new-folder' }),
    item('newFile', 'New file', reason, false, { testId: 'new-file' }),
    item('uploadFiles', 'Upload files…', reason, false, { testId: 'new-upload-files' }),
    item('uploadFolder', 'Upload folder…', reason, false, { testId: 'new-upload-folder' }),
  ]
}

export type DefaultView = 'auto' | 'list' | 'grid'

/** The view options menu: hidden files, the default view of folders, Go to folder and the start folder. */
export function viewOptionsItems(o: {
  showHidden: boolean
  defaultView: DefaultView
  hiddenShortcut: string
  goToShortcut: string
  startFolder: StartFolderItem
}): EntryMenuItem[] {
  const radio = (action: EntryAction, label: string, value: DefaultView, extra: Partial<EntryMenuItem> = {}) =>
    item(action, label, null, false, { role: 'radio', checked: o.defaultView === value, testId: `view-option-${value}`, ...extra })
  return [
    item('toggleHidden', 'Show hidden files', null, false, {
      role: 'checkbox',
      checked: o.showHidden,
      shortcut: o.hiddenShortcut,
      testId: 'view-option-hidden',
    }),
    radio('defaultViewAuto', 'Automatic', 'auto', { separatorBefore: true, heading: 'Default view' }),
    radio('defaultViewList', 'List', 'list'),
    radio('defaultViewGrid', 'Grid', 'grid'),
    item('goToFolder', 'Go to folder…', null, false, { separatorBefore: true, shortcut: o.goToShortcut, testId: 'view-option-goto' }),
    ...(o.startFolder === 'set'
      ? [item('setStartFolder', 'Set as start folder', null, false, { testId: 'view-option-start' })]
      : o.startFolder === 'reset'
        ? [item('resetStartFolder', 'Reset start folder', null, false, { testId: 'view-option-start' })]
        : []),
  ]
}
