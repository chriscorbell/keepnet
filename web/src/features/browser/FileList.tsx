import { useVirtualizer } from '@tanstack/react-virtual'
import { ArrowDown, ArrowUp } from 'lucide-react'
import { memo, useEffect, useId, useImperativeHandle, useRef } from 'react'
import { CATEGORY_LABEL, formatDate, formatSize } from '../../app/format'
import type { FileEntry } from '../../proto/generated'
import { EntryName } from './EntryName'
import type { SortKey, SortState } from './sort'
import type { EntryViewProps } from './viewTypes'

export const LIST_OVERSCAN = 10

interface RowProps extends Pick<EntryViewProps, 'node' | 'onEntryClick' | 'onEntryOpen' | 'onEntryDragStart'> {
  entry: FileEntry
  id: string
  index: number
  top: number
  height: number
  selected: boolean
  focused: boolean
  disabled: boolean
}

const Row = memo(function Row(p: RowProps) {
  const { entry } = p
  return (
    <div
      id={p.id}
      role="row"
      aria-rowindex={p.index + 2}
      aria-selected={p.selected}
      data-testid="file-row"
      data-path={entry.path}
      data-kind={entry.kind}
      className={`row${p.selected ? ' is-selected' : ''}${p.focused ? ' is-focused' : ''}${entry.hidden ? ' is-hidden-file' : ''}${entry.unreadable ? ' is-unreadable' : ''}`}
      style={{ height: p.height, transform: `translateY(${p.top}px)` }}
      draggable={entry.kind !== 'other' && !p.disabled}
      onClick={(e) => p.onEntryClick(e, entry)}
      onDoubleClick={(e) => {
        if (!(e.target as HTMLElement).closest('a')) p.onEntryOpen(entry)
      }}
      onDragStart={(e) => p.onEntryDragStart(e, entry)}
    >
      <div role="gridcell" className="cell cell-name">
        <EntryName node={p.node} entry={entry} disabled={p.disabled} />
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
              <button type="button" className="sort-btn" tabIndex={-1} onClick={() => onSort(c.key)}>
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
              />
            )
          })}
        </div>
      </div>
    </div>
  )
}
