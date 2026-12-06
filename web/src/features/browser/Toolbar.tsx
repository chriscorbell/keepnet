import { ArrowUp, Download, FileArchive, LayoutGrid, List, RefreshCw } from 'lucide-react'
import { rawHref, zipHref } from '../../api/urls'
import type { FileEntry } from '../../proto/generated'
import { Link } from '../../ui/Link'
import { browseHref } from '../../api/urls'
import { parentPath } from '../../app/paths'
import type { SortKey, SortState } from './sort'
import type { ViewMode } from './viewPrefs'
import { OFFLINE_TITLE } from './viewTypes'

export function zipName(node: string, items: readonly FileEntry[]): string {
  return items.length === 1 && items[0] ? `${items[0].name}.zip` : `${node}-files.zip`
}

interface Props {
  node: string
  path: string
  total: number
  selection: FileEntry[]
  view: ViewMode
  onView: (mode: ViewMode) => void
  sort: SortState
  onSortKey: (key: SortKey) => void
  onSortDir: () => void
  onReload: () => void
  disabled: boolean
}

export function Toolbar({ node, path, total, selection, view, onView, sort, onSortKey, onSortDir, onReload, disabled }: Props) {
  const only = selection.length === 1 ? selection[0] : undefined
  const asZip = selection.length > 1 || only?.kind === 'dir'
  const count =
    selection.length > 0 ? `${selection.length} of ${total} selected` : `${total.toLocaleString()} ${total === 1 ? 'item' : 'items'}`

  return (
    <div className="toolbar" role="toolbar" aria-label="Folder actions">
      {path !== '/' && (
        <Link href={browseHref(node, parentPath(path))} className="tool-btn" aria-label="Up one level" title="Up one level (Backspace)">
          <ArrowUp size={16} aria-hidden="true" />
        </Link>
      )}
      <button type="button" className="tool-btn" aria-label="Refresh" title="Refresh" onClick={onReload}>
        <RefreshCw size={16} aria-hidden="true" />
      </button>

      <div className="toolbar-sep" />
      <div className="seg" role="group" aria-label="View">
        <button type="button" aria-label="List view" aria-pressed={view === 'list'} title="List view" onClick={() => onView('list')}>
          <List size={16} aria-hidden="true" />
        </button>
        <button type="button" aria-label="Grid view" aria-pressed={view === 'grid'} title="Grid view" onClick={() => onView('grid')}>
          <LayoutGrid size={16} aria-hidden="true" />
        </button>
      </div>

      {view === 'grid' && (
        <div className="sort-group">
          <label className="visually-hidden" htmlFor="grid-sort">
            Sort by
          </label>
          <select id="grid-sort" value={sort.key} onChange={(e) => onSortKey(e.target.value as SortKey)}>
            <option value="name">Name</option>
            <option value="size">Size</option>
            <option value="mtime">Modified</option>
            <option value="kind">Kind</option>
          </select>
          <button
            type="button"
            className="tool-btn"
            aria-label={sort.dir === 'asc' ? 'Sort ascending' : 'Sort descending'}
            title={sort.dir === 'asc' ? 'Ascending' : 'Descending'}
            onClick={onSortDir}
          >
            <ArrowUp size={16} aria-hidden="true" className={sort.dir === 'desc' ? 'flip' : ''} />
          </button>
        </div>
      )}

      <div className="toolbar-spacer" />
      <span className="item-count" aria-live="polite" data-testid="item-count">
        {count}
      </span>

      {selection.length > 0 &&
        (asZip ? (
          disabled ? (
            <span className="tool-link is-disabled" data-testid="download-zip" aria-disabled="true" title={OFFLINE_TITLE}>
              <FileArchive size={16} aria-hidden="true" />
              Download as zip
            </span>
          ) : (
            <a
              className="tool-link"
              data-testid="download-zip"
              href={zipHref(
                node,
                selection.map((e) => e.path),
                zipName(node, selection),
              )}
              download={zipName(node, selection)}
            >
              <FileArchive size={16} aria-hidden="true" />
              Download as zip
            </a>
          )
        ) : (
          only &&
          only.kind === 'file' &&
          (disabled ? (
            <span className="tool-link is-disabled" data-testid="download-file" aria-disabled="true" title={OFFLINE_TITLE}>
              <Download size={16} aria-hidden="true" />
              Download
            </span>
          ) : (
            <a className="tool-link" data-testid="download-file" href={rawHref(node, only.path, { download: true })} download={only.name}>
              <Download size={16} aria-hidden="true" />
              Download
            </a>
          ))
        ))}
    </div>
  )
}
