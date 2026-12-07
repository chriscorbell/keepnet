import { FolderOpen } from 'lucide-react'
import {
  lazy,
  Suspense,
  useCallback,
  useEffect,
  useEffectEvent,
  useMemo,
  useRef,
  useState,
  type DragEvent,
  type MouseEvent,
  type ReactNode,
} from 'react'
import { describeError } from '../../api/client'
import { browseHref, rawHref } from '../../api/urls'
import { navigate, replaceLocation, useLocationKey } from '../../app/location'
import { baseName, parentPath } from '../../app/paths'
import { setStartFolder, updatePrefs, usePrefs } from '../../app/prefs'
import { confirmDiscardEdits, editWithin } from '../../app/unsaved'
import type { FileEntry, NodeSummary } from '../../proto/generated'
import { Button } from '../../ui/Button'
import { EmptyState } from '../../ui/EmptyState'
import { useMediaQuery, usePhone, useTapOpens } from '../../ui/hooks'
import { pasteDecision, useClipboard } from '../fileops/clipboard'
import { endInternalDrag, startInternalDrag } from '../fileops/dnd'
import { notifyFolderChanged, useFolderChanged } from '../fileops/changes'
import { useNotices } from '../fileops/FileOpsProvider'
import { entryBlockReason, writeBlockReason } from '../fileops/permissions'
import { useFileOps } from '../fileops/useFileOps'
import { recordRecent } from '../library/api'
import { usePins } from '../library/pins'
import { useNodeList } from '../nodes/nodes'
import { startPathOf } from '../nodes/startFolder'
import { useDetailsOpen, setDetailsOpen } from '../details/state'
import { QuickLook } from '../preview/QuickLook'
import { pickUpload } from '../upload/pick'
import { triggerDownload } from './download'
import { applyDragPayload, buildDragPayload } from './dragOut'
import { DestinationPicker } from './DestinationPicker'
import { entryMenuItems, folderMenuItems, selectionMenuItems, viewerMenuItems, type EntryAction, type StartFolderItem } from './entryMenu'
import { EntryMenu, type MenuPoint } from './EntryMenu'
import { FileGrid } from './FileGrid'
import { FileList } from './FileList'
import { setFolderActionTarget, type FolderAction } from './folderActions'
import { isHidden, visibleEntries } from './hidden'
import { DetailsPane, DetailsSheet } from './lazyDetails'
import { LoadBoundary } from './LoadBoundary'
import { newFolderName, validateName } from './newFolder'
import { clickMode, emptySelection, NAV_KEYS, nextIndex, reduceSelection, type NavKey, type SelectionAction } from './selection'
import { SelectionBar } from './SelectionBar'
import { browserShortcut, fileShortcut, isApplePlatform, shortcutLabel, type FileShortcut } from './shortcuts'
import { sortEntries, toggleSort, type SortKey, type SortState } from './sort'
import { Toolbar } from './Toolbar'
import { isTyping, isTypeKey, typeAhead, type TypeState } from './typeToSelect'
import { automaticView, chooseDefaultView, chooseFolderView, resolveView, saveSort, sortOf, type ViewMode } from './viewPrefs'
import { focusFiles, offlineTitle, type RenameState, type ViewHandle } from './viewTypes'
import { planZip, ZIP_TOO_LARGE_TITLE } from './zipPlan'

// Dialogs that few visits need: loaded the first time they open.
const NewFileDialog = lazy(() => import('./NewFileDialog'))
const GoToDialog = lazy(() => import('./GoToDialog'))

export const ROW_HEIGHT = 36
export const ROW_HEIGHT_PHONE = 48
const PAGE = 15
const NOT_DOWNLOADABLE = "This item isn't a file or a folder, so it can't be downloaded."

function isEditable(el: Element | null): boolean {
  if (!(el instanceof HTMLElement)) return false
  return el.isContentEditable || el.tagName === 'INPUT' || el.tagName === 'TEXTAREA' || el.tagName === 'SELECT'
}

/**
 * The open actions menu: one entry's (from its "Actions for …" button, which is `anchor`, or a
 * right-click at `at`), a multi-selection's, or the folder's own (a right-click on empty space).
 */
type MenuState =
  | { kind: 'entry'; entry: FileEntry; anchor: HTMLElement | null; at: MenuPoint | null }
  | { kind: 'selection'; entries: readonly FileEntry[]; at: MenuPoint }
  | { kind: 'folder'; at: MenuPoint }

/** The first reason any of `reasons` gives, or null when none does. */
function firstReason(reasons: Iterable<string | null>): string | null {
  for (const r of reasons) if (r) return r
  return null
}

interface Props {
  node: string
  path: string
  /** The node's summary: whether it is online, writable and which paths are read-only. */
  summary: NodeSummary
  entries: readonly FileEntry[]
  /** The node is offline: keep what's on screen, but downloads can't start. */
  disabled: boolean
  /** The listing comes from the index: dim it a little. */
  cached?: boolean
  banner?: ReactNode
  onReload: () => void
}

/** A loaded folder: sorting, selection, keyboard, drag-out and the list/grid views. */
export function FolderView({ node, path, summary, entries, disabled, cached = false, banner, onReload }: Props) {
  // The owner's preferences, live: a change on another device or from the toggle shows here at once.
  const prefs = usePrefs()
  const sort: SortState = sortOf(prefs)
  // The automatic view is decided once per visit, so uploading pictures into a folder doesn't flip it under the user.
  const [autoView] = useState<ViewMode>(() => automaticView(entries))
  const view = resolveView(prefs, summary.id, path, autoView)
  const showHidden = prefs.show_hidden
  const [sel, setSel] = useState(emptySelection)
  /** The viewer (quick look) is open on the file under the keyboard cursor. */
  const [quickLook, setQuickLook] = useState(false)
  /** The Details pane beside the list (not on a phone), kept in the owner's prefs. */
  const [detailsOpen] = useDetailsOpen()
  /** The entry whose Details sheet is open (a phone's actions menu). */
  const [detailsEntry, setDetailsEntry] = useState<FileEntry | null>(null)
  /** Select mode: the touch way to pick several entries. Taps toggle, checkboxes show, the selection bar has the actions. */
  const [selectMode, setSelectMode] = useState(false)
  /** The actions menu that is open, if any. */
  const [menu, setMenu] = useState<MenuState | null>(null)
  const [picker, setPicker] = useState<{ op: 'copy' | 'move'; entries: readonly FileEntry[] } | null>(null)
  /** The viewer was closed under the open picker: where the picker would give the keyboard back is gone. */
  const refocusAfterPicker = useRef(false)
  useEffect(() => {
    if (picker !== null || !refocusAfterPicker.current) return
    refocusAfterPicker.current = false
    focusFiles()
  }, [picker])
  const [newFileOpen, setNewFileOpen] = useState(false)
  const [goToOpen, setGoToOpen] = useState(false)
  /** A file just made here: once it is listed it is selected and opened in quick look, its editor ready to type. */
  const pendingOpen = useRef<string | null>(null)
  const [focusEditorPath, setFocusEditorPath] = useState<string | null>(null)
  /** The letters typed so far in the list (type-to-select). */
  const typing = useRef<TypeState | null>(null)
  const phone = usePhone()
  const tapOpens = useTapOpens()
  /** A touch screen: a long press keeps the browser's own behavior, so right-click menus are for a mouse. */
  const coarse = useMediaQuery('(pointer: coarse)')
  const handle = useRef<ViewHandle>(null)
  const columns = useRef(1)
  const [rename, setRename] = useState<RenameState | null>(null)
  /** A path to scroll into view as soon as it shows up in the listing (a new folder, a renamed item). */
  // Quick look's "discard unsaved edits?" check, for the list's own ways of leaving the previewed file.
  const quickLookGuard = useRef<((action: () => void) => void) | null>(null)
  const scrollPending = useRef<string | null>(null)
  const orderRef = useRef<readonly string[]>([])
  const fileOps = useFileOps()
  const clipboard = useClipboard()
  const nodeList = useNodeList()
  const notices = useNotices()
  const stars = usePins()

  // Changes whenever the listing does, so the Details pane asks again about the folder itself.
  const revision = useMemo(() => `${entries.length}-${entries.reduce((m, e) => Math.max(m, e.mtime_ms ?? 0), 0)}`, [entries])
  const visible = useMemo(() => visibleEntries(entries, showHidden), [entries, showHidden])
  const sorted = useMemo(() => sortEntries(visible, sort), [visible, sort])
  const order = useMemo(() => sorted.map((e) => e.path), [sorted])
  const focusIndex = useMemo(() => (sel.focus === null ? -1 : order.indexOf(sel.focus)), [order, sel.focus])
  const selection = useMemo(() => sorted.filter((e) => sel.selected.has(e.path)), [sorted, sel.selected])

  // The viewer shows the file under the keyboard cursor, or a lone selected one.
  const quickEntry = sorted[focusIndex] ?? (selection.length === 1 ? (selection[0] ?? null) : null)
  // Its neighbors are the next files in the list's order: folders (and anything that isn't a file) are skipped.
  const neighbor = (delta: -1 | 1): number => {
    for (let i = focusIndex + delta; focusIndex >= 0 && i >= 0 && i < sorted.length; i += delta) if (sorted[i]?.kind === 'file') return i
    return -1
  }
  const prevFileIndex = neighbor(-1)
  const nextFileIndex = neighbor(1)

  /** Paths in this folder that are starred (the badge after the name). */
  const starredPaths = useMemo(() => {
    const set = new Set<string>()
    for (const p of stars.pins) if (p.node === node) set.add(p.path)
    return set
  }, [stars.pins, node])
  const isStarred = (e: FileEntry) => starredPaths.has(e.path)

  const dispatch = useCallback((action: SelectionAction) => setSel((s) => reduceSelection(s, action, order)), [order])
  const setColumns = useCallback((n: number) => {
    columns.current = n
  }, [])

  // Why changes can't be made: the node (offline, read-only paths) or a cached listing.
  const offlineReason = disabled
    ? summary.online
      ? `${node} is reconnecting. Changes need the listing to be live.`
      : `${node} is offline. Changes need the node online.`
    : null
  const writeReason = writeBlockReason(summary, path) ?? offlineReason
  const entryReason = useCallback((entry: FileEntry) => entryBlockReason(summary, entry) ?? offlineReason, [summary, offlineReason])
  const selectionReason = useMemo(
    () => (selection.length === 0 ? writeReason : firstReason(selection.map(entryReason))),
    [selection, writeReason, entryReason],
  )
  const decision = pasteDecision(clipboard.clip, { node, dir: path }, nodeList)
  // "Set as start folder" in the folder's menu, or "Reset" when this is the folder the owner chose.
  const startFolder: StartFolderItem =
    prefs.start_folders[summary.id] === path ? 'reset' : startPathOf(summary, prefs) === path ? null : 'set'

  // Reload when uploads, moves, trash or restore touch this folder. The old listing stays up (and
  // with it the selection and scroll position) until the new one arrives.
  useFolderChanged(node, path, onReload)

  const flushScroll = useCallback(() => {
    const path = scrollPending.current
    const index = path === null ? -1 : orderRef.current.indexOf(path)
    if (index === -1) return
    scrollPending.current = null
    handle.current?.scrollToIndex(index)
  }, [])
  useEffect(() => {
    orderRef.current = order
    flushScroll()
  }, [order, flushScroll])

  /** Selects a name that was just created or renamed, and brings it into view once it's listed. */
  const reveal = useCallback(
    (path: string) => {
      dispatch({ type: 'click', path, mode: 'replace' })
      scrollPending.current = path
      flushScroll()
    },
    [dispatch, flushScroll],
  )

  const focusList = useCallback(() => {
    // After an inline field goes away, give the keyboard back to the list, unless the user went elsewhere.
    requestAnimationFrame(() => {
      if (document.activeElement === document.body || document.activeElement === null) {
        document.querySelector<HTMLElement>('[data-focus-scope="files"]')?.focus({ preventScroll: true })
      }
    })
  }, [])

  const startRename = (entry: FileEntry) => {
    const reason = entryReason(entry)
    if (reason) {
      notices.error(reason)
      return
    }
    scrollPending.current = entry.path
    flushScroll()
    setRename({ path: entry.path, error: null })
  }

  const commitRename = useCallback(
    async (entry: FileEntry, name: string): Promise<boolean> => {
      const problem = validateName(
        name,
        entries.map((e) => e.name),
        entry.name,
      )
      if (problem) {
        setRename({ path: entry.path, error: problem })
        return false
      }
      if (name === entry.name) {
        setRename(null)
        focusList()
        return true
      }
      // Renaming the file that is open in the editor with unsaved changes would lose them.
      if (editWithin(node, [entry]) && !(await confirmDiscardEdits())) {
        setRename(null)
        focusList()
        return true
      }
      try {
        const renamed = await fileOps.rename(node, entry, name)
        setRename(null)
        if (isHidden(renamed) && !showHidden) {
          notices.info(`Renamed to ${renamed.name}. Hidden files are off, so it isn't listed. Press ${shortcutLabel('toggleHidden')} to show them.`)
        } else reveal(renamed.path)
        focusList()
        return true
      } catch (e) {
        setRename({ path: entry.path, error: describeError(e) })
        return false
      }
    },
    [entries, fileOps, node, focusList, reveal, showHidden, notices],
  )

  const cancelRename = useCallback(() => {
    setRename(null)
    focusList()
  }, [focusList])

  const newFolder = async () => {
    if (writeReason) {
      notices.error(writeReason)
      return
    }
    try {
      const made = await fileOps.mkdir(node, path, newFolderName(entries.map((e) => e.name)))
      reveal(made.path)
      setRename({ path: made.path, error: null })
    } catch (e) {
      notices.error(describeError(e))
    }
  }

  const newFile = () => {
    if (writeReason) notices.error(writeReason)
    else setNewFileOpen(true)
  }

  /** The file the dialog made: reload, then select it and open it in quick look (see the effect below). */
  const onFileCreated = (made: FileEntry) => {
    pendingOpen.current = made.path
    notifyFolderChanged(node, path)
  }

  // A second press of the same action while one is still running (a held key, a double click)
  // must not start it again.
  const running = useRef(new Set<string>())
  const once = (action: string, work: () => Promise<unknown>) => {
    if (running.current.has(action)) return
    running.current.add(action)
    void work()
      .catch(() => undefined)
      .finally(() => running.current.delete(action))
  }

  /**
   * Trashes `items`. Trashing the file the viewer holds unsaved edits of asks once (the viewer's
   * own question), then closes the viewer before the work starts: the edits are given up, so
   * nothing asks a second time and the viewer isn't left open on a file that is gone.
   */
  const trashNow = (items: readonly FileEntry[]) => {
    const go = () => once('trash', () => fileOps.trash(node, items))
    if (quickLook && editWithin(node, items)) {
      guarded(() => {
        afterViewer.current = go
        closeQuickLook()
      })
    } else go()
  }
  const trash = () => {
    if (selection.length === 0) return
    if (selectionReason) notices.error(selectionReason)
    else trashNow(selection)
  }
  const cut = () => {
    if (selection.length === 0) return
    if (selectionReason) {
      notices.error(selectionReason)
      return
    }
    // The cut file is meant to go somewhere else: if it is open with unsaved edits, ask now.
    if (!editWithin(node, selection)) clipboard.cut(node, path, selection)
    else once('cut', async () => (await confirmDiscardEdits()) && clipboard.cut(node, path, selection))
  }
  const copy = () => {
    if (selection.length === 0) return
    if (offlineReason) notices.error(offlineReason)
    else clipboard.copy(node, path, selection)
  }
  const paste = () => {
    if (writeReason) notices.error(writeReason)
    else if (!decision.ok) (clipboard.clip ? notices.error : notices.info)(decision.reason)
    else once('paste', () => fileOps.paste({ node, dir: path }))
  }

  /**
   * Stars `items`, or takes them all off Starred when every one already is. Sockets and devices
   * can't be starred. Says what happened (the star badge alone is easy to miss on a key press).
   */
  const starEntries = (items: readonly FileEntry[]) => {
    const list = items.filter((e) => e.kind === 'dir' || e.kind === 'file')
    if (list.length === 0) return
    const remove = list.every(isStarred)
    const targets = remove ? list : list.filter((e) => !isStarred(e))
    for (const e of targets) {
      const kind = e.kind === 'dir' ? 'dir' : 'file'
      void (remove ? stars.toggle(node, e.path, kind) : stars.pin(node, e.path, kind))
    }
    const what = targets.length === 1 ? `“${targets[0]!.name}”` : `${targets.length} items`
    notices.info(remove ? `Removed ${what} from Starred` : `Added ${what} to Starred`)
  }

  const exitSelectMode = () => {
    setSelectMode(false)
    dispatch({ type: 'clear' })
  }

  /** Downloads a file, or a folder or several items as one zip. */
  const downloadEntries = (items: readonly FileEntry[]) => {
    if (disabled) {
      notices.error(offlineTitle(node))
      return
    }
    const only = items.length === 1 ? items[0] : undefined
    if (only?.kind === 'other') {
      notices.error(NOT_DOWNLOADABLE)
      return
    }
    if (only?.kind === 'file') {
      triggerDownload(rawHref(node, only.path, { download: true }), only.name)
      recordRecent(node, only.path, 'downloaded')
      return
    }
    const plan = planZip(node, items, { path, total: entries.length })
    if (plan.ok) triggerDownload(plan.href, plan.name)
    else notices.error(ZIP_TOO_LARGE_TITLE)
  }

  const trashEntries = (items: readonly FileEntry[]) => {
    const reason = firstReason(items.map(entryReason))
    if (reason) notices.error(reason)
    else trashNow(items)
  }

  const openPicker = (op: 'copy' | 'move', items: readonly FileEntry[]) => {
    const reason = op === 'copy' ? offlineReason : firstReason(items.map(entryReason))
    if (reason) notices.error(reason)
    else setPicker({ op, entries: items })
  }

  /**
   * Moving the file the viewer holds unsaved edits of loses them, but only once a destination is
   * confirmed: the picker opens with the edits and the viewer untouched, and this runs when
   * "Move here" is pressed. It asks once; a "no" keeps the edits, the viewer and the picker. A
   * "yes" closes the viewer first (see trashNow) and resolves once it is gone, so nothing asks again.
   */
  const discardEditsForMove = async (items: readonly FileEntry[]): Promise<boolean> => {
    if (!quickLook || !editWithin(node, items)) return true
    if (!(await confirmDiscardEdits())) return false
    await new Promise<void>((resolve) => {
      afterViewer.current = resolve
      closeQuickLook(false)
    })
    // The picker's own focus return went with the viewer's menu: the list gets the keyboard when the picker closes.
    refocusAfterPicker.current = true
    return true
  }

  // The list is inert behind the viewer, so the keyboard goes back to it (and queued work starts) once the viewer is gone.
  const refocusList = useRef(false)
  const closeQuickLook = useCallback((refocus = true) => {
    setQuickLook(false)
    setFocusEditorPath(null)
    if (refocus) refocusList.current = true
  }, [])

  // Work waiting for the viewer to be gone: its unsaved-edit registration is dropped as it unmounts.
  const afterViewer = useRef<(() => void) | null>(null)
  useEffect(() => {
    if (quickLook) return
    if (refocusList.current) {
      refocusList.current = false
      // The close button (or the viewer) held focus; the list is where the arrow keys should land.
      focusFiles()
    }
    const run = afterViewer.current
    afterViewer.current = null
    run?.()
  }, [quickLook])

  const runEntryAction = (entry: FileEntry, action: EntryAction) => {
    switch (action) {
      case 'open':
        if (entry.kind === 'dir') navigate(browseHref(node, entry.path))
        else if (!disabled) {
          window.open(rawHref(node, entry.path), '_blank', 'noopener')
          recordRecent(node, entry.path, 'opened')
        }
        break
      case 'quickLook':
        guarded(() => {
          dispatch({ type: 'click', path: entry.path, mode: 'replace' })
          setQuickLook(true)
        })
        break
      case 'download':
        downloadEntries([entry])
        break
      case 'details':
        setDetailsEntry(entry)
        break
      case 'star':
        starEntries([entry])
        break
      case 'select':
        // It moves the keyboard cursor (and with it the quick look entry): ask about unsaved edits first.
        guarded(() => {
          setSelectMode(true)
          dispatch({ type: 'click', path: entry.path, mode: 'replace' })
        })
        break
      case 'rename':
        startRename(entry)
        break
      case 'copyTo':
        openPicker('copy', [entry])
        break
      case 'moveTo':
        openPicker('move', [entry])
        break
      case 'trash':
        trashEntries([entry])
        break
      default:
        runFolderAction(action)
    }
  }

  /** What the viewer's "⋯" menu asks for the file it shows (Details is the viewer's own). */
  const runViewerAction = (entry: FileEntry, action: EntryAction) => {
    switch (action) {
      case 'download':
        downloadEntries([entry])
        break
      case 'star':
        starEntries([entry])
        break
      case 'rename':
        // The name is edited in the list: leave the viewer first (through the unsaved-edits check).
        guarded(() => {
          closeQuickLook(false)
          startRename(entry)
        })
        break
      case 'copyTo':
        openPicker('copy', [entry])
        break
      case 'moveTo':
        openPicker('move', [entry])
        break
      case 'trash':
        trashEntries([entry])
        break
    }
  }

  /** The right-click menu of a multi-selection: everything in it acts on all of `items`. */
  const runSelectionAction = (items: readonly FileEntry[], action: EntryAction) => {
    if (action === 'download') downloadEntries(items)
    else if (action === 'star') starEntries(items)
    else if (action === 'copyTo') openPicker('copy', items)
    else if (action === 'moveTo') openPicker('move', items)
    else if (action === 'trash') trashEntries(items)
  }

  /** The folder's own right-click menu. */
  const runFolderAction = (action: EntryAction) => {
    if (action === 'newFolder') void newFolder()
    else if (action === 'newFile') newFile()
    else if (action === 'uploadFiles') pickUpload('files')
    else if (action === 'uploadFolder') pickUpload('folder')
    else if (action === 'paste') paste()
    else runViewOption(action)
  }

  /** The view options menu (hidden files, the default view, Go to folder) and the start folder, which the folder's own menu has too. */
  const runViewOption = (action: EntryAction) => {
    if (action === 'setStartFolder') {
      setStartFolder(summary.id, path)
      notices.info(`${node} now opens at ${baseName(path) || '/'}`)
    } else if (action === 'resetStartFolder') {
      setStartFolder(summary.id, null)
      notices.info(`${node} opens at its default folder again`)
    } else if (action === 'toggleHidden') {
      // Hiding the file open in quick look closes it, through the unsaved-edits check.
      if (showHidden && quickLook && quickEntry && isHidden(quickEntry)) {
        const hide = () => {
          updatePrefs({ show_hidden: false })
          closeQuickLook()
        }
        const guard = quickLookGuard.current
        if (guard) guard(hide)
        else hide()
      } else updatePrefs({ show_hidden: !showHidden })
    } else if (action === 'defaultViewAuto') chooseDefaultView(null)
    else if (action === 'defaultViewList') chooseDefaultView('list')
    else if (action === 'defaultViewGrid') chooseDefaultView('grid')
    else if (action === 'goToFolder') setGoToOpen(true)
  }

  /** What the New menu (the sidebar's, the toolbar's) asks of this folder. */
  const runNewAction = (action: FolderAction) => {
    if (writeReason) {
      notices.error(writeReason)
      return
    }
    if (action === 'newFolder') void newFolder()
    else if (action === 'newFile') newFile()
    else pickUpload(action === 'uploadFiles' ? 'files' : 'folder')
  }
  const runNewActionRef = useRef(runNewAction)
  useEffect(() => {
    runNewActionRef.current = runNewAction
  })
  // The folder on screen takes the "+ New" menu's actions.
  useEffect(
    () => setFolderActionTarget({ node, path, writeReason, run: (action) => runNewActionRef.current(action) }),
    [node, path, writeReason],
  )

  /**
   * Opens the right-click menu for `entry` (or the folder, when there is none) at `at`, the way
   * Drive does: an entry that isn't selected becomes the selection first; one inside a selection of
   * several keeps it, and the menu acts on all of them.
   */
  const openContextMenu = (entry: FileEntry | undefined, at: MenuPoint) => {
    if (!entry) {
      setMenu({ kind: 'folder', at })
    } else if (sel.selected.has(entry.path) && selection.length > 1) {
      setMenu({ kind: 'selection', entries: selection, at })
    } else if (sel.selected.has(entry.path)) {
      setMenu({ kind: 'entry', entry, anchor: null, at })
    } else {
      // Selecting moves the keyboard cursor (and with it the quick look entry): ask about unsaved edits first.
      guarded(() => {
        dispatch({ type: 'click', path: entry.path, mode: 'replace' })
        setMenu({ kind: 'entry', entry, anchor: null, at })
      })
    }
  }

  /**
   * The ContextMenu key and Shift+F10: the menu of the entry under the cursor, under its row, or of
   * the selection when there are several and the cursor isn't on one of them (a Ctrl-click that
   * took an item out leaves the cursor there).
   */
  const openContextMenuFromKeyboard = () => {
    const cursor = sorted[focusIndex]
    const inSelection = cursor !== undefined && sel.selected.has(cursor.path)
    const entry = selection.length > 1 && !inSelection ? selection[0] : (cursor ?? (selection.length === 1 ? selection[0] : undefined))
    const scope = document.querySelector<HTMLElement>('[data-focus-scope="files"]')
    const el = entry
      ? [...(scope?.querySelectorAll<HTMLElement>('[data-path]') ?? [])].find((r) => r.dataset.path === entry.path)
      : undefined
    const box = (el ?? scope)?.getBoundingClientRect()
    const at = box ? { x: box.left + 24, y: el ? box.bottom : box.top + 24 } : { x: 24, y: 24 }
    if (selection.length > 1 && !inSelection) setMenu({ kind: 'selection', entries: selection, at })
    else openContextMenu(entry, at)
  }

  const bulkZip = useMemo(
    () => (selectMode && (selection.length > 1 || selection[0]?.kind === 'dir') ? planZip(node, selection, { path, total: entries.length }) : null),
    [selectMode, selection, node, path, entries.length],
  )
  const bulkDownloadReason = disabled
    ? offlineTitle(node)
    : selection.length === 1 && selection[0]?.kind === 'other'
      ? NOT_DOWNLOADABLE
      : bulkZip && !bulkZip.ok
        ? ZIP_TOO_LARGE_TITLE
        : null

  /** The entry F2 renames: the one under the keyboard cursor, or a lone selected one. */
  const renameTarget = sorted[focusIndex] ?? (selection.length === 1 ? selection[0] : undefined)
  /** What Cmd/Ctrl+Enter downloads: the selection, or the entry under the cursor when nothing is selected. */
  const downloadTargets = selection.length > 0 ? selection : renameTarget ? [renameTarget] : []

  const runShortcut = (action: FileShortcut): boolean => {
    switch (action) {
      case 'rename':
        if (!renameTarget) return false
        startRename(renameTarget)
        return true
      case 'trash':
        if (selection.length === 0) return false
        trash()
        return true
      case 'cut':
      case 'copy':
        // With text selected on the page, the browser's own copy is what's wanted.
        if (selection.length === 0 || window.getSelection()?.toString()) return false
        if (action === 'cut') cut()
        else copy()
        return true
      case 'paste':
        paste()
        return true
      case 'newFolder':
        void newFolder()
        return true
      case 'star':
        if (downloadTargets.filter((e) => e.kind !== 'other').length === 0) return false
        starEntries(downloadTargets)
        return true
      case 'download':
        if (downloadTargets.length === 0) return false
        downloadEntries(downloadTargets)
        return true
    }
  }

  const guarded = useCallback(
    (action: () => void) => {
      const guard = quickLook ? quickLookGuard.current : null
      if (guard) guard(action)
      else action()
    },
    [quickLook],
  )

  // A new file shows up in the listing: select it and open it in quick look with the editor ready.
  useEffect(() => {
    const wanted = pendingOpen.current
    if (wanted === null) return
    const made = entries.find((e) => e.path === wanted)
    if (!made) return
    pendingOpen.current = null
    if (isHidden(made) && !showHidden) {
      notices.info(`Created ${made.name}. Hidden files are off, so it isn't listed. Press ${shortcutLabel('toggleHidden')} to show them.`)
      return
    }
    guarded(() => {
      reveal(made.path)
      setFocusEditorPath(made.path)
      setQuickLook(true)
    })
  })

  /**
   * Double-click and Enter: a folder opens, a file opens in quick look (Cmd/Ctrl+Enter, the
   * toolbar, the actions menu and quick look's header download it).
   */
  const open = useCallback(
    (entry: FileEntry) => {
      if (entry.kind === 'dir') navigate(browseHref(node, entry.path))
      else if (entry.kind === 'file') {
        guarded(() => {
          // Quick look shows the keyboard cursor. A file that already has it keeps the selection
          // it is part of; any other file becomes the selection. (Read from the state update, so
          // this callback, which every row gets, doesn't change with each cursor move.)
          setSel((s) => (s.focus === entry.path ? s : reduceSelection(s, { type: 'click', path: entry.path, mode: 'replace' }, order)))
          setQuickLook(true)
        })
      }
    },
    [node, guarded, order],
  )

  // A link with `?open=<path>` (a search hit on a file) opens that file here in the viewer, once per
  // link. The hint is taken out of the address first, without the unsaved-edits question (the page
  // stays), so declining a question about another open file doesn't bring the hint back.
  const locationKey = useLocationKey()
  const hintContext = useRef({ entries, sorted, showHidden, guarded, reveal, notices })
  useEffect(() => {
    hintContext.current = { entries, sorted, showHidden, guarded, reveal, notices }
  })
  useEffect(() => {
    // Only for the address as it is now (a second pass of this effect sees it already tidied).
    if (window.location.pathname + window.location.search !== locationKey) return
    const q = locationKey.indexOf('?')
    if (q === -1) return
    const params = new URLSearchParams(locationKey.slice(q))
    const wanted = params.get('open')
    if (wanted === null) return
    params.delete('open')
    const rest = params.toString()
    replaceLocation(`${locationKey.slice(0, q)}${rest ? `?${rest}` : ''}`)
    const ctx = hintContext.current
    const found = ctx.sorted.find((x) => x.path === wanted && x.kind === 'file')
    if (found) {
      ctx.guarded(() => {
        ctx.reveal(found.path)
        setQuickLook(true)
      })
      return
    }
    const hidden = ctx.entries.find((x) => x.path === wanted && x.kind === 'file' && isHidden(x))
    if (hidden && !ctx.showHidden) {
      ctx.notices.info(`Hidden files are off, so ${hidden.name} isn't listed. Press ${shortcutLabel('toggleHidden')} to show them.`)
    } else {
      ctx.notices.info(`${baseName(wanted)} wasn't found in this folder.`)
    }
  }, [locationKey])

  // The editor takes the keyboard only when the new file first opens: stepping away and back to it
  // later leaves the keyboard with the list.
  const focusEditorSeen = useRef(false)
  useEffect(() => {
    if (focusEditorPath === null) {
      focusEditorSeen.current = false
      return
    }
    if (quickEntry?.path === focusEditorPath) focusEditorSeen.current = true
    else if (focusEditorSeen.current) setFocusEditorPath(null)
  }, [focusEditorPath, quickEntry?.path])

  const stepQuickLook = useCallback(
    (delta: -1 | 1) => {
      const next = delta < 0 ? prevFileIndex : nextFileIndex
      if (next < 0) return
      dispatch({ type: 'moveTo', index: next, extend: false })
      handle.current?.scrollToIndex(next)
    },
    [prevFileIndex, nextFileIndex, dispatch],
  )

  const onEntryClick = useCallback(
    (e: MouseEvent, entry: FileEntry) => {
      const mode = clickMode(e, selectMode)
      guarded(() => {
        // With a mouse a click only selects, wherever it lands (the name's link never follows a
        // plain click), and a double-click opens. On a phone or touch screen a tap opens instead,
        // as in a phone's file app: a folder navigates...
        if (tapOpens && !selectMode && mode === 'replace' && entry.kind === 'dir') {
          navigate(browseHref(node, entry.path))
          return
        }
        dispatch({ type: 'click', path: entry.path, mode })
        // ...and a file opens in quick look (its header has the download button).
        if (tapOpens && !selectMode && mode === 'replace' && entry.kind === 'file') setQuickLook(true)
      })
    },
    [dispatch, tapOpens, guarded, selectMode, node],
  )

  const onEntryDragStart = useCallback(
    (e: DragEvent, entry: FileEntry) => {
      if (disabled || entry.kind === 'other') {
        e.preventDefault()
        return
      }
      const payload = buildDragPayload({
        origin: window.location.origin,
        node,
        dragged: entry,
        selected: selection,
        folder: { path, total: entries.length },
      })
      // Too big for one zip: there's nothing to drag out to the desktop, but moving inside Keepnet still works.
      if (!payload.tooLarge) applyDragPayload(e.dataTransfer, payload)
      startInternalDrag(e.dataTransfer, node, path, sel.selected.has(entry.path) ? selection : [entry])
    },
    [disabled, node, path, entries.length, selection, sel.selected],
  )

  const onKey = useEffectEvent((e: KeyboardEvent) => {
    if (e.defaultPrevented) return
    // The actions menu has the keyboard while it is open. If focus slipped out of it, Escape still
    // closes it, and no other key may act on the list underneath.
    if (menu) {
      if (e.key === 'Escape') {
        e.preventDefault()
        setMenu(null)
        focusFiles()
      }
      return
    }
    // The viewer is modal and has the keyboard (its own listener handles Escape, Space and the arrows).
    if (quickLook) return
    const target = e.target instanceof Element ? e.target : null
    if (isEditable(target) || target?.closest('[role="dialog"], [role="menu"]')) return
    const inScope = target === null || target === document.body || target.closest('[data-focus-scope="files"]') !== null
    const plain = !e.ctrlKey && !e.metaKey && !e.altKey

    // Hidden files and Go to folder work wherever the keyboard is in the folder view.
    const browserAction = browserShortcut(e, isApplePlatform())
    if (browserAction) {
      e.preventDefault()
      if (!e.repeat) runViewOption(browserAction === 'toggleHidden' ? 'toggleHidden' : 'goToFolder')
      return
    }

    // Type-to-select: letters jump to the first entry that starts with them. A first S is the
    // star shortcut instead; in the middle of a word ("sa…", "re-s-ume") it is a letter like the rest.
    const now = Date.now()
    const starKey = inScope && fileShortcut(e, isApplePlatform()) === 'star' && !isTyping(typing.current, now)
    if (inScope && !e.repeat && !starKey && isTypeKey(e, typing.current, now)) {
      e.preventDefault()
      const result = typeAhead(typing.current, e.key, now, sorted.map((x) => x.name), focusIndex)
      typing.current = result.state
      const index = result.index
      if (index !== null) {
        const scope = target?.closest<HTMLElement>('[data-focus-scope="files"]')
        if (scope && document.activeElement !== scope) scope.focus({ preventScroll: true })
        guarded(() => {
          dispatch({ type: 'moveTo', index, extend: false })
          handle.current?.scrollToIndex(index)
        })
      }
      return
    }
    // A mistyped letter is taken back with Backspace instead of leaving for the parent folder.
    if (inScope && plain && e.key === 'Backspace' && isTyping(typing.current, now)) {
      e.preventDefault()
      const prefix = [...typing.current.prefix].slice(0, -1).join('')
      typing.current = prefix === '' ? null : { prefix, at: now }
      return
    }

    if (inScope && (e.key === 'ContextMenu' || (e.key === 'F10' && e.shiftKey && plain))) {
      e.preventDefault()
      openContextMenuFromKeyboard()
      return
    }

    const action = inScope ? fileShortcut(e, isApplePlatform()) : null
    // A held key repeats: acting again would trash whatever is selected by then, or paste twice.
    if (action && e.repeat) {
      e.preventDefault()
      return
    }
    if (action && runShortcut(action)) {
      e.preventDefault()
      return
    }

    if (e.key === 'Escape') {
      if (selectMode) exitSelectMode()
      else if (sel.selected.size > 0) dispatch({ type: 'clear' })
    } else if ((e.ctrlKey || e.metaKey) && !e.altKey && e.key.toLowerCase() === 'a') {
      if (!inScope) return
      e.preventDefault()
      dispatch({ type: 'selectAll' })
    } else if (e.key === 'Backspace' && plain && !e.repeat) {
      if (path === '/' || (target && target !== document.body && !inScope)) return
      e.preventDefault()
      navigate(browseHref(node, parentPath(path)))
    } else if (NAV_KEYS.has(e.key) && plain && inScope) {
      e.preventDefault()
      const key = e.key
      // A click on a name link or sort header leaves DOM focus there. Pull it back to the list so a
      // later Enter or Space acts on the keyboard cursor, not on whatever was clicked last.
      const scope = target?.closest<HTMLElement>('[data-focus-scope="files"]')
      if (scope && document.activeElement !== scope) scope.focus({ preventScroll: true })
      const next = nextIndex(key as NavKey, focusIndex, {
        count: sorted.length,
        columns: view === 'grid' ? columns.current : 1,
        page: PAGE,
      })
      if (next === null) return
      const extend = e.shiftKey
      guarded(() => {
        dispatch({ type: 'moveTo', index: next, extend })
        handle.current?.scrollToIndex(next)
      })
    } else if (e.key === 'Enter' && plain && inScope) {
      // Links and buttons outside the list (toolbar, breadcrumb) keep their own Enter. Inside it, an
      // element still holding focus is one the user just tabbed to or clicked (navigation keys move
      // focus back to the list), so it keeps Enter too. A name is the exception: a click on it
      // leaves focus on its link, and Enter there opens the entry like Enter on the list.
      if (target?.closest('a:not(.entry-name), button, summary')) return
      const entry = sorted[focusIndex] ?? (selection.length === 1 ? selection[0] : undefined)
      if (entry) {
        e.preventDefault()
        const scope = target?.closest<HTMLElement>('[data-focus-scope="files"]')
        if (scope && document.activeElement !== scope) scope.focus({ preventScroll: true })
        open(entry)
      }
    } else if (e.key === ' ' && inScope && target?.closest('button') === null) {
      // A click on a file name leaves focus on its link; Space there is still the list's Space, not
      // a page scroll. Pull focus back to the list so the arrows that follow work from the cursor.
      e.preventDefault()
      const scope = target?.closest<HTMLElement>('[data-focus-scope="files"]')
      if (scope && document.activeElement !== scope) scope.focus({ preventScroll: true })
      // Only a file opens (a folder's Space does nothing; Enter or a double-click goes into it).
      if (quickEntry?.kind === 'file') setQuickLook(true)
    }
  })

  useEffect(() => {
    const handler = (e: KeyboardEvent) => onKey(e)
    window.addEventListener('keydown', handler)
    return () => window.removeEventListener('keydown', handler)
  }, [])

  // A right-click in the list or grid opens the actions menu at the pointer: an entry's (see
  // openContextMenu) or, on empty space, the folder's. Shift+right-click keeps the browser's own
  // menu ("Save link as", "Copy link"), and so do touch screens (a long press) and text fields.
  const onContextMenu = useEffectEvent((e: globalThis.MouseEvent) => {
    if (e.defaultPrevented || e.shiftKey || coarse) return
    const target = e.target instanceof Element ? e.target : null
    if (!target?.closest('.folder-body') || target.closest('input, textarea, [data-testid="quicklook"], [role="dialog"]')) return
    e.preventDefault()
    // The keyboard's menu key already opened the menu (and may still fire this event). The column
    // headers aren't the folder's empty space.
    if (menu || target.closest('.list-head')) return
    const el = target.closest<HTMLElement>('[data-testid="file-row"], [data-testid="file-tile"]')
    const entry = el ? sorted.find((x) => x.path === el.dataset.path) : undefined
    // The right-click just blurred this entry's rename field, which is committing the new name:
    // a menu now would act on the old one.
    if (entry && rename?.path === entry.path) return
    openContextMenu(entry, { x: e.clientX, y: e.clientY })
  })

  useEffect(() => {
    const handler = (e: globalThis.MouseEvent) => onContextMenu(e)
    window.addEventListener('contextmenu', handler)
    return () => window.removeEventListener('contextmenu', handler)
  }, [])

  const onEntryMenu = useCallback(
    (entry: FileEntry, anchor: HTMLElement) => setMenu({ kind: 'entry', entry, anchor, at: null }),
    [],
  )

  const changeView = (mode: ViewMode) => chooseFolderView(summary.id, path, mode)
  const changeSort = (next: SortState) => saveSort(next)

  const shared = {
    node,
    entries: sorted,
    selected: sel.selected,
    focusPath: sel.focus,
    disabled,
    onEntryClick,
    onEntryOpen: open,
    onEntryDragStart,
    onEntryDragEnd: endInternalDrag,
    rename,
    onRenameCommit: commitRename,
    onRenameCancel: cancelRename,
    selectMode,
    onEntryMenu,
    menuPath: menu?.kind === 'entry' && menu.anchor ? menu.entry.path : null,
    starred: starredPaths,
    ref: handle,
  }

  return (
    <div className={`folder${cached ? ' is-cached' : ''}`}>
      <Toolbar
        node={node}
        path={path}
        total={visible.length}
        zipTotal={entries.length}
        selection={selection}
        view={view}
        onView={changeView}
        sort={sort}
        onSortKey={(key: SortKey) => changeSort({ ...sort, key })}
        onSortDir={() => changeSort({ ...sort, dir: sort.dir === 'asc' ? 'desc' : 'asc' })}
        onReload={onReload}
        disabled={disabled}
        selectMode={selectMode}
        onToggleSelect={() => (selectMode ? exitSelectMode() : setSelectMode(true))}
        viewOptions={{ showHidden, defaultView: prefs.default_view ?? 'auto', startFolder, onAction: runViewOption }}
        details={phone ? undefined : { open: detailsOpen, onToggle: () => setDetailsOpen(!detailsOpen) }}
        actions={{
          writeReason,
          selectionReason,
          copyReason: offlineReason,
          clip: clipboard.clip,
          paste: decision,
          onRename: () => selection[0] && startRename(selection[0]),
          onCut: cut,
          onCopy: copy,
          onTrash: trash,
          onPaste: paste,
        }}
      />
      {banner}
      <div className="folder-body">
        {entries.length === 0 ? (
          <EmptyState icon={FolderOpen} title="This folder is empty" testId="empty-folder" />
        ) : visible.length === 0 ? (
          <EmptyState icon={FolderOpen} title="This folder only has hidden items" testId="hidden-only-folder">
            <Button onClick={() => updatePrefs({ show_hidden: true })}>Show hidden files</Button>
          </EmptyState>
        ) : view === 'list' ? (
          <FileList
            {...shared}
            focusIndex={focusIndex}
            sort={sort}
            onSort={(key) => changeSort(toggleSort(sort, key))}
            rowHeight={phone ? ROW_HEIGHT_PHONE : ROW_HEIGHT}
          />
        ) : (
          <FileGrid {...shared} onColumns={setColumns} />
        )}
        {detailsOpen && !phone && (
          <div className="folder-details" data-testid="details-slot">
            <DetailsPane node={summary} folder={path} selection={selection} revision={revision} onClose={() => setDetailsOpen(false)} />
          </div>
        )}
      </div>
      {quickLook && (
        <QuickLook
          node={node}
          entry={quickEntry?.kind === 'file' ? quickEntry : null}
          disabled={disabled}
          canPrev={prevFileIndex >= 0}
          canNext={nextFileIndex >= 0}
          onStep={stepQuickLook}
          onClose={() => closeQuickLook()}
          onGone={() => closeQuickLook()}
          guardRef={quickLookGuard}
          autoFocusEditor={focusEditorPath !== null && focusEditorPath === quickEntry?.path}
          menuItems={
            quickEntry?.kind === 'file'
              ? viewerMenuItems(
                  { download: disabled ? offlineTitle(node) : null, change: entryReason(quickEntry), copy: offlineReason },
                  quickEntry.name,
                  isStarred(quickEntry),
                )
              : undefined
          }
          onMenuAction={runViewerAction}
        />
      )}
      {detailsEntry && (
        <DetailsSheet
          node={summary}
          entry={detailsEntry}
          onClose={() => {
            setDetailsEntry(null)
            focusFiles()
          }}
        />
      )}
      {/* Quick look covers the window; the bar (above the transfers pill) would draw over it. */}
      {selectMode && !quickLook && (
        <SelectionBar
          count={selection.length}
          total={sorted.length}
          reasons={{ download: bulkDownloadReason, copy: offlineReason, change: selectionReason }}
          onSelectAll={() => dispatch({ type: 'selectAll' })}
          onDownload={() => downloadEntries(selection)}
          onCopyTo={() => openPicker('copy', selection)}
          onMoveTo={() => openPicker('move', selection)}
          onTrash={trash}
          onCancel={exitSelectMode}
        />
      )}
      {menu?.kind === 'entry' && (
        <EntryMenu
          name={menu.entry.name}
          anchor={menu.anchor}
          at={menu.at}
          items={entryMenuItems(
            menu.entry.kind,
            {
              download: disabled ? offlineTitle(node) : null,
              change: entryReason(menu.entry),
              copy: offlineReason,
            },
            menu.entry.name,
            { details: phone, starred: isStarred(menu.entry) },
          )}
          onSelect={(action) => runEntryAction(menu.entry, action)}
          onClose={() => setMenu(null)}
        />
      )}
      {menu?.kind === 'selection' && (
        <EntryMenu
          name={`${menu.entries.length} items`}
          anchor={null}
          at={menu.at}
          items={selectionMenuItems({
            download: disabled
              ? offlineTitle(node)
              : planZip(node, menu.entries, { path, total: entries.length }).ok
                ? null
                : ZIP_TOO_LARGE_TITLE,
            change: firstReason(menu.entries.map(entryReason)),
            copy: offlineReason,
          }, {
            starrable: menu.entries.some((e) => e.kind === 'dir' || e.kind === 'file'),
            allStarred: menu.entries.filter((e) => e.kind !== 'other').every(isStarred),
          })}
          onSelect={(action) => runSelectionAction(menu.entries, action)}
          onClose={() => setMenu(null)}
        />
      )}
      {menu?.kind === 'folder' && (
        <EntryMenu
          name="this folder"
          anchor={null}
          at={menu.at}
          items={folderMenuItems(
            { write: writeReason, paste: clipboard.clip ? (writeReason ?? (decision.ok ? null : decision.reason)) : null },
            clipboard.clip !== null,
            startFolder,
          )}
          onSelect={runFolderAction}
          onClose={() => setMenu(null)}
        />
      )}
      {newFileOpen && (
        <LoadBoundary
          onError={() => {
            setNewFileOpen(false)
            notices.error("Couldn't load the New file dialog. Reload the page and try again.")
          }}
        >
        <Suspense fallback={null}>
          <NewFileDialog
            node={node}
            dir={path}
            existing={entries.map((e) => e.name)}
            onCreated={onFileCreated}
            onClose={() => {
              setNewFileOpen(false)
              focusFiles()
            }}
          />
        </Suspense>
        </LoadBoundary>
      )}
      {goToOpen && (
        <LoadBoundary
          onError={() => {
            setGoToOpen(false)
            notices.error("Couldn't load Go to folder. Reload the page and try again.")
          }}
        >
        <Suspense fallback={null}>
          <GoToDialog
            node={node}
            path={path}
            home={summary.home_path}
            showHidden={showHidden}
            onClose={() => {
              setGoToOpen(false)
              focusFiles()
            }}
          />
        </Suspense>
        </LoadBoundary>
      )}
      {picker && (
        <DestinationPicker
          op={picker.op}
          node={node}
          dir={path}
          entries={picker.entries}
          beforeStart={picker.op === 'move' ? () => discardEditsForMove(picker.entries) : undefined}
          onClose={() => setPicker(null)}
          onStarted={() => {
            setPicker(null)
            if (selectMode) exitSelectMode()
          }}
        />
      )}
    </div>
  )
}
