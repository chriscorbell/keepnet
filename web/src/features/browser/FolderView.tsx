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
import { browseHref, rawHref } from '../../api/urls'
import { navigate } from '../../app/location'
import { parentPath } from '../../app/paths'
import type { FileEntry } from '../../proto/generated'
import { EmptyState } from '../../ui/EmptyState'
import { usePhone } from '../../ui/hooks'
import { triggerDownload } from './download'
import { applyDragPayload, buildDragPayload } from './dragOut'
import { FileGrid } from './FileGrid'
import { FileList } from './FileList'
import { emptySelection, NAV_KEYS, nextIndex, reduceSelection, type NavKey, type SelectionAction } from './selection'
import { sortEntries, toggleSort, type SortKey, type SortState } from './sort'
import { Toolbar } from './Toolbar'
import { getViewMode, loadSort, saveSort, setViewMode, type ViewMode } from './viewPrefs'
import type { ViewHandle } from './viewTypes'

export const ROW_HEIGHT = 36
export const ROW_HEIGHT_PHONE = 48
const PAGE = 15

function isEditable(el: Element | null): boolean {
  if (!(el instanceof HTMLElement)) return false
  return el.isContentEditable || el.tagName === 'INPUT' || el.tagName === 'TEXTAREA' || el.tagName === 'SELECT'
}

interface Props {
  node: string
  path: string
  entries: readonly FileEntry[]
  /** The node is offline: keep what's on screen, but downloads can't start. */
  disabled: boolean
  banner?: ReactNode
  onReload: () => void
}

/** A loaded folder: sorting, selection, keyboard, drag-out and the list/grid views. */
export function FolderView({ node, path, entries, disabled, banner, onReload }: Props) {
  const [sort, setSort] = useState<SortState>(loadSort)
  const [view, setView] = useState<ViewMode>(() => getViewMode(node, path))
  const [sel, setSel] = useState(emptySelection)
  const phone = usePhone()
  const handle = useRef<ViewHandle>(null)
  const columns = useRef(1)

  const sorted = useMemo(() => sortEntries(entries, sort), [entries, sort])
  const order = useMemo(() => sorted.map((e) => e.path), [sorted])
  const focusIndex = useMemo(() => (sel.focus === null ? -1 : order.indexOf(sel.focus)), [order, sel.focus])
  const selection = useMemo(() => sorted.filter((e) => sel.selected.has(e.path)), [sorted, sel.selected])

  const dispatch = useCallback((action: SelectionAction) => setSel((s) => reduceSelection(s, action, order)), [order])
  const setColumns = useCallback((n: number) => {
    columns.current = n
  }, [])

  const open = useCallback(
    (entry: FileEntry) => {
      if (entry.kind === 'dir') navigate(browseHref(node, entry.path))
      else if (entry.kind === 'file' && !disabled) triggerDownload(rawHref(node, entry.path, { download: true }), entry.name)
    },
    [node, disabled],
  )

  const onEntryClick = useCallback(
    (e: MouseEvent, entry: FileEntry) => {
      const mode = e.shiftKey ? 'range' : e.ctrlKey || e.metaKey ? 'toggle' : 'replace'
      dispatch({ type: 'click', path: entry.path, mode })
    },
    [dispatch],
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
        selected: sorted.filter((x) => sel.selected.has(x.path)),
        folder: { path, total: sorted.length },
      })
      if (payload.tooLarge) {
        e.preventDefault()
        return
      }
      applyDragPayload(e.dataTransfer, payload)
    },
    [disabled, node, path, sorted, sel.selected],
  )

  const onKey = useEffectEvent((e: KeyboardEvent) => {
    if (e.defaultPrevented) return
    const target = e.target instanceof Element ? e.target : null
    if (isEditable(target) || target?.closest('[role="dialog"], [role="menu"]')) return
    const inScope = target === null || target === document.body || target.closest('[data-focus-scope="files"]') !== null
    const plain = !e.ctrlKey && !e.metaKey && !e.altKey

    if (e.key === 'Escape') {
      if (sel.selected.size > 0) dispatch({ type: 'clear' })
    } else if ((e.ctrlKey || e.metaKey) && !e.altKey && e.key.toLowerCase() === 'a') {
      if (!inScope) return
      e.preventDefault()
      dispatch({ type: 'selectAll' })
    } else if (e.key === 'Backspace' && plain) {
      if (path === '/' || (target && target !== document.body && !inScope)) return
      e.preventDefault()
      navigate(browseHref(node, parentPath(path)))
    } else if (NAV_KEYS.has(e.key) && plain && inScope) {
      e.preventDefault()
      // A click on a name link or sort header leaves DOM focus there. Pull it back to the list so a
      // later Enter or Space acts on the keyboard cursor, not on whatever was clicked last.
      const scope = target?.closest<HTMLElement>('[data-focus-scope="files"]')
      if (scope && document.activeElement !== scope) scope.focus({ preventScroll: true })
      const next = nextIndex(e.key as NavKey, focusIndex, {
        count: sorted.length,
        columns: view === 'grid' ? columns.current : 1,
        page: PAGE,
      })
      if (next === null) return
      dispatch({ type: 'moveTo', index: next, extend: e.shiftKey })
      handle.current?.scrollToIndex(next)
    } else if (e.key === 'Enter' && plain && inScope) {
      // Links and buttons outside the list (toolbar, breadcrumb) keep their own Enter. Inside it, an
      // element still holding focus is one the user just tabbed to or clicked (navigation keys move
      // focus back to the list), so it keeps Enter too.
      if (target?.closest('a, button, summary')) return
      const entry = sorted[focusIndex] ?? (selection.length === 1 ? selection[0] : undefined)
      if (entry) {
        e.preventDefault()
        open(entry)
      }
    } else if (e.key === ' ' && inScope && target?.closest('a, button') === null) {
      // Reserved for quick look (M3). Don't let it scroll the page meanwhile.
      e.preventDefault()
    }
  })

  useEffect(() => {
    const handler = (e: KeyboardEvent) => onKey(e)
    window.addEventListener('keydown', handler)
    return () => window.removeEventListener('keydown', handler)
  }, [])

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
    ref: handle,
  }

  return (
    <div className="folder">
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
      />
      {banner}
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
    </div>
  )
}
