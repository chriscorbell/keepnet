import { useVirtualizer } from '@tanstack/react-virtual'
import { ArrowDown, ArrowUp } from 'lucide-react'
import { memo, useEffect, useId, useImperativeHandle, useRef } from 'react'
import { CATEGORY_LABEL, formatDate, formatSize } from '../../app/format'
import type { FileEntry } from '../../proto/generated'
import { useDropTarget } from '../fileops/dnd'
import { EntryName } from './EntryName'
import { ActionsButton, SelectCheck } from './RowActions'
import type { SortKey, SortState } from './sort'
import { noop, refuseRename, type EntryViewProps, type RenameState } from './viewTypes'

export const LIST_OVERSCAN = 10

interface RowProps
  extends Pick<EntryViewProps, 'node' | 'onEntryClick' | 'onEntryOpen' | 'onEntryDragStart' | 'onEntryMenu'>,
    Required<Pick<EntryViewProps, 'onEntryDragEnd' | 'onRenameCommit' | 'onRenameCancel'>> {
  entry: FileEntry
  id: string
  index: number
  top: number
  height: number
  selected: boolean
  focused: boolean
  disabled: boolean
  /** Set only for the row being renamed. */
  rename: RenameState | null
  selectMode: boolean
  menuOpen: boolean
  starred: boolean
}

const Row = memo(function Row(p: RowProps) {
  const { entry } = p
  // Folders take drops of Keepnet items (moves and copies); the hook says when one would be refused.
  const drop = useDropTarget(entry.kind === 'dir' ? { node: p.node, dir: entry.path } : null)
  const { onRenameCommit, onRenameCancel } = p
  const renaming = p.rename
    ? { error: p.rename.error, onCommit: (name: string) => onRenameCommit(entry, name), onCancel: onRenameCancel }
    : null
  return (
    <div
      id={p.id}
      role="row"
      aria-rowindex={p.index + 2}
      aria-selected={p.selected}
      data-testid="file-row"
      data-path={entry.path}
      data-kind={entry.kind}
      className={`row${p.selected ? ' is-selected' : ''}${p.focused ? ' is-focused' : ''}${entry.hidden ? ' is-hidden-file' : ''}${entry.unreadable ? ' is-unreadable' : ''}${drop.state === 'valid' ? ' is-drop-valid' : ''}${drop.state === 'invalid' ? ' is-drop-invalid' : ''}`}
      title={drop.state === 'invalid' ? (drop.reason ?? undefined) : undefined}
      style={{ height: p.height, transform: `translateY(${p.top}px)` }}
      draggable={entry.kind !== 'other' && !p.disabled && !renaming}
      onClick={(e) => p.onEntryClick(e, entry)}
      onDoubleClick={(e) => {
        // In select mode two quick taps are two toggles, not an "open". A double-click in the
        // rename field selects a word there.
        if (!p.selectMode && !(e.target as HTMLElement).closest('input')) p.onEntryOpen(entry)
      }}
      onDragStart={(e) => p.onEntryDragStart(e, entry)}
      onDragEnd={p.onEntryDragEnd}
      {...drop.handlers}
    >
      <div role="gridcell" className={`cell cell-name${renaming ? ' is-renaming' : ''}`}>
        {p.selectMode && <SelectCheck selected={p.selected} />}
        <EntryName node={p.node} entry={entry} disabled={p.disabled} rename={renaming} starred={p.starred} />
      </div>
      <div role="gridcell" className="cell cell-size">
        {entry.kind === 'dir' ? '—' : formatSize(entry.size)}
      </div>
      <div role="gridcell" className="cell cell-mtime">
        {formatDate(entry.mtime_ms)}
      </div>
      <div role="gridcell" className="cell cell-kind">
        {CATEGORY_LABEL[entry.category]}
      </div>
      <div role="gridcell" className="cell cell-actions">
        {p.onEntryMenu && !renaming && <ActionsButton entry={entry} open={p.menuOpen} onMenu={p.onEntryMenu} />}
      </div>
    </div>
  )
})

const COLUMNS: { key: SortKey; label: string; className: string }[] = [
  { key: 'name', label: 'Name', className: 'cell-name' },
  { key: 'size', label: 'Size', className: 'cell-size' },
  { key: 'mtime', label: 'Modified', className: 'cell-mtime' },
  { key: 'kind', label: 'Kind', className: 'cell-kind' },
]

interface Props extends EntryViewProps {
  sort: SortState
  onSort: (key: SortKey) => void
  /** 36 on desktop, 48 on phones. */
  rowHeight: number
  /** Index of the keyboard cursor, for aria-activedescendant. */
  focusIndex: number
}

/** A virtualized list: only the rows near the viewport exist in the DOM. */
export function FileList({
  node,
  entries,
  selected,
  focusPath,
  focusIndex,
  disabled,
  sort,
  onSort,
  rowHeight,
  onEntryClick,
  onEntryOpen,
  onEntryDragStart,
  onEntryDragEnd = noop,
  rename = null,
  onRenameCommit = refuseRename,
  onRenameCancel = noop,
  selectMode = false,
  onEntryMenu,
  menuPath = null,
  starred,
  ref,
}: Props) {
  const scrollRef = useRef<HTMLDivElement>(null)
  const baseId = useId()

  // The virtualizer is used only inside this component, so skipping memoization is fine.
  // eslint-disable-next-line react-hooks/incompatible-library
  const virtualizer = useVirtualizer({
    count: entries.length,
    getScrollElement: () => scrollRef.current,
    estimateSize: () => rowHeight,
    overscan: LIST_OVERSCAN,
  })

  useEffect(() => {
    virtualizer.measure()
  }, [rowHeight, virtualizer])

  useImperativeHandle(
    ref,
    () => ({ scrollToIndex: (index) => virtualizer.scrollToIndex(index, { align: 'auto' }) }),
    [virtualizer],
  )

  const items = virtualizer.getVirtualItems()
  const activeId = focusIndex >= 0 ? `${baseId}-${focusIndex}` : undefined

  return (
    <div
      className="filelist"
      role="grid"
      aria-label="Files"
      aria-multiselectable="true"
      aria-rowcount={entries.length + 1}
      aria-activedescendant={activeId}
      tabIndex={0}
      data-focus-scope="files"
    >
      <div className="list-head" role="row" aria-rowindex={1}>
        {COLUMNS.map((c) => {
          const active = sort.key === c.key
          return (
            <div
              key={c.key}
              role="columnheader"
              className={`cell ${c.className}`}
              aria-sort={active ? (sort.dir === 'asc' ? 'ascending' : 'descending') : 'none'}
            >
              <button type="button" className="sort-btn" onClick={() => onSort(c.key)}>
                {c.label}
                {active && (sort.dir === 'asc' ? <ArrowUp size={13} aria-hidden="true" /> : <ArrowDown size={13} aria-hidden="true" />)}
              </button>
            </div>
          )
        })}
      </div>
      <div ref={scrollRef} className="scroll" role="rowgroup" data-testid="file-list">
        <div className="list-space" style={{ height: virtualizer.getTotalSize() }}>
          {items.map((v) => {
            const entry = entries[v.index]
            if (!entry) return null
            return (
              <Row
                key={v.key}
                id={`${baseId}-${v.index}`}
                index={v.index}
                entry={entry}
                node={node}
                top={v.start}
                height={rowHeight}
                selected={selected.has(entry.path)}
                focused={focusPath === entry.path}
                disabled={disabled}
                onEntryClick={onEntryClick}
                onEntryOpen={onEntryOpen}
                onEntryDragStart={onEntryDragStart}
                onEntryDragEnd={onEntryDragEnd}
                rename={rename?.path === entry.path ? rename : null}
                onRenameCommit={onRenameCommit}
                onRenameCancel={onRenameCancel}
                selectMode={selectMode}
                onEntryMenu={onEntryMenu}
                menuOpen={menuPath === entry.path}
                starred={starred?.has(entry.path) ?? false}
              />
            )
          })}
        </div>
      </div>
    </div>
  )
}
