import { useVirtualizer } from '@tanstack/react-virtual'
import { memo, useEffect, useImperativeHandle, useRef, useState } from 'react'
import { formatSize } from '../../app/format'
import type { FileEntry } from '../../proto/generated'
import { useDropTarget } from '../fileops/dnd'
import { Thumb, useThumbExtensions, wantsThumb } from '../preview/Thumb'
import { EntryName } from './EntryName'
import { CategoryIcon } from './icons'
import { ActionsButton, SelectCheck } from './RowActions'
import { noop, refuseRename, type EntryViewProps, type RenameState } from './viewTypes'

export const TILE_MIN_WIDTH = 132
export const TILE_GAP = 10
export const TILE_HEIGHT = 128
export const GRID_PADDING = 12

/** How many tiles fit in a row of the given inner width. */
export function gridColumns(width: number): number {
  return Math.max(1, Math.floor((width - GRID_PADDING * 2 + TILE_GAP) / (TILE_MIN_WIDTH + TILE_GAP)))
}

interface TileProps
  extends Pick<EntryViewProps, 'node' | 'onEntryClick' | 'onEntryOpen' | 'onEntryDragStart' | 'onEntryMenu'>,
    Required<Pick<EntryViewProps, 'onEntryDragEnd' | 'onRenameCommit' | 'onRenameCancel'>> {
  entry: FileEntry
  selected: boolean
  focused: boolean
  disabled: boolean
  /** Extensions the hub can thumbnail, or null while that's unknown. */
  thumbs: ReadonlySet<string> | null
  /** Set only for the tile being renamed. */
  rename: RenameState | null
  selectMode: boolean
  menuOpen: boolean
  starred: boolean
}

const Tile = memo(function Tile(p: TileProps) {
  const { entry } = p
  const drop = useDropTarget(entry.kind === 'dir' ? { node: p.node, dir: entry.path } : null)
  const { onRenameCommit, onRenameCancel } = p
  const renaming = p.rename
    ? { error: p.rename.error, onCommit: (name: string) => onRenameCommit(entry, name), onCancel: onRenameCancel }
    : null
  return (
    <div
      role="gridcell"
      aria-selected={p.selected}
      data-testid="file-tile"
      data-path={entry.path}
      data-kind={entry.kind}
      className={`tile${p.selected ? ' is-selected' : ''}${p.focused ? ' is-focused' : ''}${entry.hidden ? ' is-hidden-file' : ''}${drop.state === 'valid' ? ' is-drop-valid' : ''}${drop.state === 'invalid' ? ' is-drop-invalid' : ''}`}
      title={drop.state === 'invalid' ? (drop.reason ?? undefined) : undefined}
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
      {p.selectMode && <SelectCheck selected={p.selected} />}
      {p.onEntryMenu && !renaming && <ActionsButton entry={entry} open={p.menuOpen} onMenu={p.onEntryMenu} />}
      <div className="tile-thumb">
        {(() => {
          const icon = <CategoryIcon category={entry.category} size={44} strokeWidth={1.25} />
          // Offline nodes too: the hub serves thumbnails it already has without the agent, and a miss
          // (503) isn't remembered as a failure.
          return wantsThumb(entry, p.thumbs) ? <Thumb node={p.node} entry={entry} fallback={icon} /> : icon
        })()}
      </div>
      <div className={`tile-name${renaming ? ' is-renaming' : ''}`}>
        <EntryName node={p.node} entry={entry} disabled={p.disabled} icon={false} rename={renaming} starred={p.starred} />
      </div>
      <div className="tile-meta">{entry.kind === 'dir' ? 'Folder' : formatSize(entry.size)}</div>
    </div>
  )
})

interface Props extends EntryViewProps {
  /** Reports the column count so keyboard navigation can move by rows. */
  onColumns: (columns: number) => void
}

/** A virtualized thumbnail grid: virtual rows, each holding as many tiles as fit. */
export function FileGrid({
  node,
  entries,
  selected,
  focusPath,
  disabled,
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
  onColumns,
  ref,
}: Props) {
  const scrollRef = useRef<HTMLDivElement>(null)
  const [width, setWidth] = useState(900)
  const columns = gridColumns(width)
  const thumbs = useThumbExtensions()

  useEffect(() => {
    const el = scrollRef.current
    if (!el || typeof ResizeObserver === 'undefined') return
    const ro = new ResizeObserver(() => setWidth(el.clientWidth))
    ro.observe(el)
    return () => ro.disconnect()
  }, [])

  useEffect(() => onColumns(columns), [columns, onColumns])

  const rowCount = Math.ceil(entries.length / columns)
  // The virtualizer is used only inside this component, so skipping memoization is fine.
  // eslint-disable-next-line react-hooks/incompatible-library
  const virtualizer = useVirtualizer({
    count: rowCount,
    getScrollElement: () => scrollRef.current,
    estimateSize: () => TILE_HEIGHT + TILE_GAP,
    overscan: 4,
  })

  useImperativeHandle(
    ref,
    () => ({
      scrollToIndex: (index) => virtualizer.scrollToIndex(Math.floor(index / columns), { align: 'auto' }),
    }),
    [virtualizer, columns],
  )

  return (
    <div className="filegrid" role="grid" aria-label="Files" aria-multiselectable="true" tabIndex={0} data-focus-scope="files">
      <div ref={scrollRef} className="scroll" data-testid="file-grid">
        <div className="grid-space" style={{ height: virtualizer.getTotalSize() + GRID_PADDING * 2 }}>
          {virtualizer.getVirtualItems().map((v) => {
            const from = v.index * columns
            const slice = entries.slice(from, from + columns)
            return (
              <div
                key={v.key}
                role="row"
                className="grid-row"
                style={{
                  height: TILE_HEIGHT,
                  transform: `translateY(${v.start + GRID_PADDING}px)`,
                  gridTemplateColumns: `repeat(${columns}, minmax(0, 1fr))`,
                }}
              >
                {slice.map((entry) => (
                  <Tile
                    key={entry.path}
                    node={node}
                    entry={entry}
                    selected={selected.has(entry.path)}
                    focused={focusPath === entry.path}
                    disabled={disabled}
                    thumbs={thumbs}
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
                ))}
              </div>
            )
          })}
        </div>
      </div>
    </div>
  )
}
