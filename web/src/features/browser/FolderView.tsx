import { FolderOpen } from 'lucide-react'
import {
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
import { navigate } from '../../app/location'
import { parentPath } from '../../app/paths'
import { confirmDiscardEdits, editWithin } from '../../app/unsaved'
import type { FileEntry, NodeSummary } from '../../proto/generated'
import { EmptyState } from '../../ui/EmptyState'
import { useMediaQuery, usePhone, useTapOpens } from '../../ui/hooks'
import { pasteDecision, useClipboard } from '../fileops/clipboard'
import { endInternalDrag, startInternalDrag } from '../fileops/dnd'
import { useFolderChanged } from '../fileops/changes'
import { useNotices } from '../fileops/FileOpsProvider'
import { entryBlockReason, writeBlockReason } from '../fileops/permissions'
import { useFileOps } from '../fileops/useFileOps'
import { recordRecent } from '../library/api'
import { useNodeList } from '../nodes/nodes'
import { QuickLook } from '../preview/QuickLook'
import { pickUpload } from '../upload/pick'
import { triggerDownload } from './download'
import { applyDragPayload, buildDragPayload } from './dragOut'
import { DestinationPicker } from './DestinationPicker'
import { entryMenuItems, folderMenuItems, selectionMenuItems, type EntryAction } from './entryMenu'
import { EntryMenu, type MenuPoint } from './EntryMenu'
import { FileGrid } from './FileGrid'
import { FileList } from './FileList'
import { newFolderName, validateName } from './newFolder'
import { clickMode, emptySelection, NAV_KEYS, nextIndex, reduceSelection, type NavKey, type SelectionAction } from './selection'
import { SelectionBar } from './SelectionBar'
import { fileShortcut, isApplePlatform, type FileShortcut } from './shortcuts'
import { sortEntries, toggleSort, type SortKey, type SortState } from './sort'
import { Toolbar } from './Toolbar'
import { getViewMode, loadSort, saveSort, setViewMode, type ViewMode } from './viewPrefs'
import { focusFiles, offlineTitle, type RenameState, type ViewHandle } from './viewTypes'
import { planZip, ZIP_TOO_LARGE_TITLE } from './zipPlan'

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
  const [sort, setSort] = useState<SortState>(loadSort)
  const [view, setView] = useState<ViewMode>(() => getViewMode(node, path))
  const [sel, setSel] = useState(emptySelection)
  const [quickLook, setQuickLook] = useState(false)
  /** Select mode: the touch way to pick several entries. Taps toggle, checkboxes show, the selection bar has the actions. */
  const [selectMode, setSelectMode] = useState(false)
  /** The actions menu that is open, if any. */
  const [menu, setMenu] = useState<MenuState | null>(null)
  const [picker, setPicker] = useState<{ op: 'copy' | 'move'; entries: readonly FileEntry[] } | null>(null)
  const phone = usePhone()
  const tapOpens = useTapOpens()
  /** A touch screen: a long press keeps the browser's own behavior, so right-click menus are for a mouse. */
  const coarse = useMediaQuery('(pointer: coarse)')
  const handle = useRef<ViewHandle>(null)
  const columns = useRef(1)
  const [rename, setRename] = useState<RenameState | null>(null)
  /** A path to scroll into view as soon as it shows up in the listing (a new folder, a renamed item). */
  const scrollPending = useRef<string | null>(null)
  const orderRef = useRef<readonly string[]>([])
  const fileOps = useFileOps()
  const clipboard = useClipboard()
  const nodeList = useNodeList()
  const notices = useNotices()

  const sorted = useMemo(() => sortEntries(entries, sort), [entries, sort])
  const order = useMemo(() => sorted.map((e) => e.path), [sorted])
  const focusIndex = useMemo(() => (sel.focus === null ? -1 : order.indexOf(sel.focus)), [order, sel.focus])
  const selection = useMemo(() => sorted.filter((e) => sel.selected.has(e.path)), [sorted, sel.selected])

  // Quick look shows the file under the keyboard cursor, or a lone selected one.
  const quickEntry = sorted[focusIndex] ?? (selection.length === 1 ? (selection[0] ?? null) : null)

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
        reveal(renamed.path)
        focusList()
        return true
      } catch (e) {
        setRename({ path: entry.path, error: describeError(e) })
        return false
      }
    },
    [entries, fileOps, node, focusList, reveal],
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

  const trash = () => {
    if (selection.length === 0) return
    if (selectionReason) notices.error(selectionReason)
    else once('trash', () => fileOps.trash(node, selection))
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
    else once('trash', () => fileOps.trash(node, items))
  }

  const openPicker = (op: 'copy' | 'move', items: readonly FileEntry[]) => {
    const reason = op === 'copy' ? offlineReason : firstReason(items.map(entryReason))
    if (reason) notices.error(reason)
    else setPicker({ op, entries: items })
  }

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

  /** The right-click menu of a multi-selection: everything in it acts on all of `items`. */
  const runSelectionAction = (items: readonly FileEntry[], action: EntryAction) => {
    if (action === 'download') downloadEntries(items)
    else if (action === 'copyTo') openPicker('copy', items)
    else if (action === 'moveTo') openPicker('move', items)
    else if (action === 'trash') trashEntries(items)
  }

  /** The folder's own right-click menu. */
  const runFolderAction = (action: EntryAction) => {
    if (action === 'newFolder') void newFolder()
    else if (action === 'uploadFiles') pickUpload('files')
    else if (action === 'uploadFolder') pickUpload('folder')
    else if (action === 'paste') paste()
  }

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
      case 'download':
        if (downloadTargets.length === 0) return false
        downloadEntries(downloadTargets)
        return true
    }
  }

  // Quick look's "discard unsaved edits?" check, for the list's own ways of leaving the previewed file.
  const quickLookGuard = useRef<((action: () => void) => void) | null>(null)
  const guarded = useCallback(
    (action: () => void) => {
      const guard = quickLook ? quickLookGuard.current : null
      if (guard) guard(action)
      else action()
    },
    [quickLook],
  )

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

  const closeQuickLook = useCallback(() => {
    setQuickLook(false)
    // The close button (or the overlay) held focus; the list is where the arrow keys should land.
    focusFiles()
  }, [])

  const stepQuickLook = useCallback(
    (delta: -1 | 1) => {
      const next = focusIndex + delta
      if (focusIndex < 0 || next < 0 || next >= order.length) return
      dispatch({ type: 'moveTo', index: next, extend: false })
      handle.current?.scrollToIndex(next)
    },
    [focusIndex, order.length, dispatch],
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
        folder: { path, total: sorted.length },
      })
      // Too big for one zip: there's nothing to drag out to the desktop, but moving inside Keepnet still works.
      if (!payload.tooLarge) applyDragPayload(e.dataTransfer, payload)
      startInternalDrag(e.dataTransfer, node, path, sel.selected.has(entry.path) ? selection : [entry])
    },
    [disabled, node, path, sorted.length, selection, sel.selected],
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
    const target = e.target instanceof Element ? e.target : null
    if (isEditable(target) || target?.closest('[role="dialog"], [role="menu"]')) return
    const inScope = target === null || target === document.body || target.closest('[data-focus-scope="files"]') !== null
    const plain = !e.ctrlKey && !e.metaKey && !e.altKey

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
      if (quickLook) guarded(closeQuickLook)
      else if (selectMode) exitSelectMode()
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
      // In the list there are no columns, so with quick look open Left and Right go to the previous and next file.
      const key = quickLook && view === 'list' && e.key === 'ArrowLeft' ? 'ArrowUp' : quickLook && view === 'list' && e.key === 'ArrowRight' ? 'ArrowDown' : e.key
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
      if (quickLook) guarded(closeQuickLook)
      else if (quickEntry) setQuickLook(true)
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

  const changeView = (mode: ViewMode) => {
    setView(mode)
    setViewMode(node, path, mode)
  }
  const changeSort = (next: SortState) => {
    setSort(next)
    saveSort(next)
  }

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
    ref: handle,
  }

  return (
    <div className={`folder${cached ? ' is-cached' : ''}`}>
      <Toolbar
        node={node}
        path={path}
        total={entries.length}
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
        actions={{
          writeReason,
          selectionReason,
          copyReason: offlineReason,
          clip: clipboard.clip,
          paste: decision,
          onNewFolder: () => void newFolder(),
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
        {quickLook && entries.length > 0 && (
          <QuickLook
            node={node}
            entry={quickEntry}
            disabled={disabled}
            canPrev={focusIndex > 0}
            canNext={focusIndex >= 0 && focusIndex < order.length - 1}
            onStep={stepQuickLook}
            onClose={closeQuickLook}
            guardRef={quickLookGuard}
          />
        )}
      </div>
      {/* On a phone quick look covers the screen; the bar (above the transfers pill) would draw over it. */}
      {selectMode && !(quickLook && phone) && (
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
          )}
          onSelect={runFolderAction}
          onClose={() => setMenu(null)}
        />
      )}
      {picker && (
        <DestinationPicker
          op={picker.op}
          node={node}
          dir={path}
          entries={picker.entries}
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
