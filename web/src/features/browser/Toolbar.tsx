import { useMemo, useState, type ReactNode } from 'react'
import {
  ArrowUp,
  ClipboardPaste,
  Copy,
  Download,
  FileArchive,
  Info,
  LayoutGrid,
  List,
  ListChecks,
  Pencil,
  Pin,
  PinOff,
  RefreshCw,
  Scissors,
  SlidersHorizontal,
  Trash2,
} from 'lucide-react'
import { describeError } from '../../api/client'
import { rawHref } from '../../api/urls'
import type { FileEntry } from '../../proto/generated'
import { Link } from '../../ui/Link'
import { browseHref } from '../../api/urls'
import { parentPath } from '../../app/paths'
import type { ClipboardState, PasteDecision } from '../fileops/clipboard'
import { useNotices } from '../fileops/FileOpsProvider'
import { recordRecent } from '../library/api'
import { usePins } from '../library/pins'
import { UploadButton } from '../upload/UploadButton'
import { viewOptionsItems, type DefaultView, type EntryAction, type StartFolderItem } from './entryMenu'
import { EntryMenu } from './EntryMenu'
import { NewButton } from './NewMenu'
import { modLabel, shortcutLabel } from './shortcuts'
import type { SortKey, SortState } from './sort'
import type { ViewMode } from './viewPrefs'
import { offlineTitle } from './viewTypes'
import { planZip, ZIP_TOO_LARGE_TITLE } from './zipPlan'

/** What the toolbar's file-management buttons do, and why they are off when they are. */
export interface FileActions {
  /** Why nothing can be created or pasted in this folder; null when it's writable. */
  writeReason: string | null
  /** Why the selected entries can't be renamed, cut or trashed; null when they can. */
  selectionReason: string | null
  /** Why nothing can be copied (the node is offline); null when it can. */
  copyReason: string | null
  clip: ClipboardState | null
  paste: PasteDecision
  onRename: () => void
  onCut: () => void
  onCopy: () => void
  onTrash: () => void
  onPaste: () => void
}

/** What the view options menu shows and where its choices go. */
export interface ViewOptionsState {
  showHidden: boolean
  defaultView: DefaultView
  startFolder: StartFolderItem
  onAction: (action: EntryAction) => void
}

interface Props {
  node: string
  path: string
  /** How many entries are listed (hidden ones left out unless they are shown). */
  total: number
  /** How many entries the folder holds, hidden ones included: only when every one of them is selected does the folder zip as a whole. */
  zipTotal: number
  selection: FileEntry[]
  view: ViewMode
  onView: (mode: ViewMode) => void
  sort: SortState
  onSortKey: (key: SortKey) => void
  onSortDir: () => void
  onReload: () => void
  disabled: boolean
  actions: FileActions
  /** Select mode is on: the selection bar has the bulk actions, so the toolbar leaves them out. */
  selectMode: boolean
  onToggleSelect: () => void
  viewOptions: ViewOptionsState
  /** The Details pane toggle; left out where the pane has no room (a phone). */
  details?: { open: boolean; onToggle: () => void }
}

/**
 * A toolbar button that can be off. An off button keeps focus and its tooltip (a real `disabled`
 * button would lose both), says why in its title and description, and ignores clicks.
 */
function ActionButton({
  icon,
  label,
  title,
  reason,
  onClick,
  testId,
  wideLabel,
  pressed,
}: {
  icon: ReactNode
  label: string
  title: string
  reason: string | null
  onClick: () => void
  testId: string
  /** Show the label next to the icon when there is room. */
  wideLabel?: boolean
  pressed?: boolean
}) {
  return (
    <button
      type="button"
      className={`tool-btn${wideLabel ? ' has-label' : ''}${reason ? ' is-disabled' : ''}`}
      data-testid={testId}
      aria-label={label}
      aria-pressed={pressed}
      aria-disabled={reason ? true : undefined}
      aria-description={reason ?? undefined}
      title={reason ?? title}
      onClick={reason ? undefined : onClick}
    >
      {icon}
      {wideLabel && (
        <span className="tool-label" aria-hidden="true">
          {label}
        </span>
      )}
    </button>
  )
}

function PinToggle({ node, path }: { node: string; path: string }) {
  const pins = usePins()
  const notices = useNotices()
  const pin = pins.findPin(node, path)
  const toggle = () => {
    const done = pin ? pins.unpin(pin.id) : pins.pin(node, path)
    done.catch((e: unknown) => notices.error(describeError(e)))
  }
  return (
    <ActionButton
      testId="pin-folder"
      icon={pin ? <PinOff size={16} aria-hidden="true" /> : <Pin size={16} aria-hidden="true" />}
      label={pin ? 'Unpin folder' : 'Pin folder'}
      title={pin ? 'Remove this folder from the pinned list' : 'Pin this folder to the sidebar'}
      reason={null}
      pressed={pin !== undefined}
      onClick={toggle}
    />
  )
}

/** The "View options" button and its menu: hidden files, the default view, Go to folder, the start folder. */
function ViewOptionsButton({ options }: { options: ViewOptionsState }) {
  const [anchor, setAnchor] = useState<HTMLElement | null>(null)
  return (
    <>
      <button
        type="button"
        className="tool-btn"
        data-testid="view-options"
        aria-label="View options"
        aria-haspopup="menu"
        aria-expanded={anchor !== null}
        title="View options"
        onClick={(e) => setAnchor(e.currentTarget)}
      >
        <SlidersHorizontal size={16} aria-hidden="true" />
      </button>
      {anchor && (
        <EntryMenu
          name="View options"
          label="View options"
          anchor={anchor}
          items={viewOptionsItems({
            showHidden: options.showHidden,
            defaultView: options.defaultView,
            hiddenShortcut: shortcutLabel('toggleHidden'),
            goToShortcut: shortcutLabel('goToFolder'),
            startFolder: options.startFolder,
          })}
          onSelect={options.onAction}
          onClose={() => setAnchor(null)}
        />
      )}
    </>
  )
}

export function Toolbar({ node, path, total, zipTotal, selection, view, onView, sort, onSortKey, onSortDir, onReload, disabled, actions, selectMode, onToggleSelect, viewOptions, details }: Props) {
  const only = selection.length === 1 ? selection[0] : undefined
  const asZip = selection.length > 1 || only?.kind === 'dir'
  // Rebuilding a multi-thousand-path URL on every render is wasteful, so keep it until the selection changes.
  const zip = useMemo(
    () => (asZip ? planZip(node, selection, { path, total: zipTotal }) : null),
    [asZip, node, selection, path, zipTotal],
  )
  const count =
    selection.length > 0 ? `${selection.length} of ${total} selected` : `${total.toLocaleString()} ${total === 1 ? 'item' : 'items'}`
  const mod = modLabel()
  const pasteReason = actions.clip ? (actions.writeReason ?? (actions.paste.ok ? null : actions.paste.reason)) : null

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

      <button
        type="button"
        className="tool-btn"
        data-testid="select-mode"
        aria-label="Select"
        aria-pressed={selectMode}
        title="Select several items"
        onClick={onToggleSelect}
      >
        <ListChecks size={16} aria-hidden="true" />
      </button>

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

      <div className="toolbar-sep" />
      <UploadButton node={node} dir={path} disabledReason={actions.writeReason} />
      <NewButton variant="toolbar" />
      <PinToggle node={node} path={path} />
      <ViewOptionsButton options={viewOptions} />

      {selection.length > 0 && !selectMode && (
        <div className="toolbar-group selection-tools">
          <div className="toolbar-sep" />
          {only && (
            <ActionButton
              testId="rename"
              icon={<Pencil size={16} aria-hidden="true" />}
              label="Rename"
              title="Rename (F2)"
              reason={actions.selectionReason}
              onClick={actions.onRename}
            />
          )}
          <ActionButton
            testId="cut"
            icon={<Scissors size={16} aria-hidden="true" />}
            label="Cut"
            title={`Cut (${mod}X)`}
            reason={actions.selectionReason}
            onClick={actions.onCut}
          />
          <ActionButton
            testId="copy"
            icon={<Copy size={16} aria-hidden="true" />}
            label="Copy"
            title={`Copy (${mod}C)`}
            reason={actions.copyReason}
            onClick={actions.onCopy}
          />
          <ActionButton
            testId="trash"
            icon={<Trash2 size={16} aria-hidden="true" />}
            label="Move to trash"
            title="Move to trash (Delete)"
            reason={actions.selectionReason}
            onClick={actions.onTrash}
          />
        </div>
      )}
      {actions.clip && (
        <ActionButton
          testId="paste"
          icon={<ClipboardPaste size={16} aria-hidden="true" />}
          label="Paste"
          title={`Paste ${actions.clip.items.length === 1 ? 'the item' : `${actions.clip.items.length} items`} here (${mod}V)`}
          reason={pasteReason}
          onClick={actions.onPaste}
          wideLabel
        />
      )}

      <div className="toolbar-spacer" />
      <span className="item-count" aria-live="polite" data-testid="item-count">
        {count}
      </span>

      {selection.length > 0 &&
        !selectMode &&
        (asZip ? (
          disabled || zip === null || !zip.ok ? (
            <span
              className="tool-link is-zip is-disabled"
              data-testid="download-zip"
              aria-disabled="true"
              aria-description={disabled ? offlineTitle(node) : ZIP_TOO_LARGE_TITLE}
              title={disabled ? offlineTitle(node) : ZIP_TOO_LARGE_TITLE}
            >
              <FileArchive size={16} aria-hidden="true" />
              <span className="tool-link-text">Download as zip</span>
            </span>
          ) : (
            <a className="tool-link is-zip" data-testid="download-zip" href={zip.href} download={zip.name} aria-label="Download as zip" title={`Download as zip (${mod}Enter)`}>
              <FileArchive size={16} aria-hidden="true" />
              <span className="tool-link-text">Download as zip</span>
            </a>
          )
        ) : (
          only &&
          only.kind === 'file' &&
          (disabled ? (
            <span
              className="tool-link is-disabled"
              data-testid="download-file"
              aria-disabled="true"
              aria-description={offlineTitle(node)}
              title={offlineTitle(node)}
            >
              <Download size={16} aria-hidden="true" />
              <span className="tool-link-text">Download</span>
            </span>
          ) : (
            <a
              className="tool-link"
              data-testid="download-file"
              href={rawHref(node, only.path, { download: true })}
              download={only.name}
              aria-label="Download"
              title={`Download (${mod}Enter)`}
              onClick={() => recordRecent(node, only.path, 'downloaded')}
            >
              <Download size={16} aria-hidden="true" />
              <span className="tool-link-text">Download</span>
            </a>
          ))
        ))}
      {details && (
        <button
          type="button"
          className="tool-btn"
          data-testid="details-toggle"
          aria-label="Details"
          aria-pressed={details.open}
          title="Details"
          onClick={details.onToggle}
        >
          <Info size={16} aria-hidden="true" />
        </button>
      )}
    </div>
  )
}
