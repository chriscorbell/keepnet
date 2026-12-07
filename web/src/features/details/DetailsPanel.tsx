import { Info, Star, X } from 'lucide-react'
import { useId, useRef, useState, type KeyboardEvent, type ReactNode } from 'react'
import { browseHref } from '../../api/urls'
import { formatDate, formatSize } from '../../app/format'
import { baseName, parentPath } from '../../app/paths'
import type { EntryDetails, FileEntry, NodeSummary } from '../../proto/generated'
import { Spinner } from '../../ui/Spinner'
import { Link } from '../../ui/Link'
import { CategoryIcon } from '../browser/icons'
import { usePins } from '../library/pins'
import { usePreviewInfo } from '../preview/usePreviewInfo'
import { Thumb, useThumbExtensions, wantsThumb } from '../preview/Thumb'
import '../preview/preview.css'
import { ActivityList } from './ActivityList'
import {
  describeCounts,
  formatCodecs,
  formatDimensions,
  formatDuration,
  formatMode,
  formatOctal,
  itemCountLabel,
  selectionTotals,
  typeLabel,
} from './format'
import { useActivity, useEntryDetails, useSettled, type DetailsState } from './useDetails'
import './details.css'

export type PanelLayout = 'pane' | 'viewer' | 'sheet'

export interface DetailsPanelProps {
  node: NodeSummary
  folder: string
  selection: readonly FileEntry[]
  onClose: () => void
  layout: PanelLayout
  /** Changes whenever the folder's listing does, so the folder's own details (item count, modified) are asked again. */
  revision?: string
}

type Tab = 'details' | 'activity'
const TABS: { id: Tab; label: string }[] = [
  { id: 'details', label: 'Details' },
  { id: 'activity', label: 'Activity' },
]

type Row = { label: string; value: ReactNode; testId?: string }

/** A fallback entry for a path nobody has described yet (the folder on screen, before the hub answers). */
function placeholderFolder(path: string): FileEntry {
  return { name: baseName(path), path, kind: 'dir', category: 'folder', size: 0 }
}

/** The rows of one entry's Details tab. Rows without a value are left out. */
export function buildRows(
  node: NodeSummary,
  entry: FileEntry,
  details: EntryDetails | null,
  media: ReturnType<typeof mediaRows>,
  /** Runs when the Location link is followed (the phone sheet closes itself). */
  onNavigate?: () => void,
): Row[] {
  const isDir = entry.kind === 'dir'
  const parent = parentPath(entry.path)
  const rows: Row[] = [{ label: 'Type', value: typeLabel(entry) }]
  if (!isDir && entry.kind === 'file') rows.push({ label: 'Size', value: `${formatSize(entry.size)} (${entry.size.toLocaleString()} bytes)` })
  if (isDir && details?.item_count !== undefined) rows.push({ label: 'Items', value: itemCountLabel(details.item_count) })
  // An image's size comes from the agent (read from its header); video's from the media probe.
  const imageDims = media.some((r) => r.label === 'Dimensions') ? null : formatDimensions(details?.width, details?.height)
  if (imageDims) rows.push({ label: 'Dimensions', value: imageDims, testId: 'details-dimensions' })
  rows.push(...media)
  if (entry.path !== '/') {
    rows.push({
      label: 'Location',
      testId: 'details-location',
      value: (
        <Link href={browseHref(node.name, parent)} className="details-location" title={`Open ${node.name}:${parent}`} onClick={onNavigate}>
          <span className="details-location-node">{node.name}</span>
          <span className="details-location-path">{parent}</span>
        </Link>
      ),
    })
  }
  if (entry.is_symlink) rows.push({ label: 'Link to', value: <span className="details-mono">{entry.link_target ?? 'unknown'}</span> })
  if (entry.mtime_ms !== undefined) rows.push({ label: 'Modified', value: formatDate(entry.mtime_ms) })
  if (details?.created_ms !== undefined) rows.push({ label: 'Created', value: formatDate(details.created_ms) })
  if (details?.owner) rows.push({ label: 'Owner', value: details.group ? `${details.owner} (group ${details.group})` : details.owner })
  else if (details?.group) rows.push({ label: 'Group', value: details.group })
  if (details?.mode !== undefined) {
    rows.push({
      label: 'Permissions',
      value: (
        <>
          <span className="details-mono">{formatMode(details.mode)}</span> <span className="details-dim">({formatOctal(details.mode)})</span>
          {details.read_only ? <span className="details-dim"> · read-only</span> : null}
        </>
      ),
    })
  } else if (details?.read_only) {
    rows.push({ label: 'Permissions', value: 'Read-only' })
  }
  return rows
}

/** Dimensions, length and codecs from the hub's media probe, as rows. */
export function mediaRows(media: { width?: number; height?: number; duration_ms?: number; video_codec?: string; audio_codec?: string } | undefined): Row[] {
  if (!media) return []
  const rows: Row[] = []
  const dims = formatDimensions(media.width, media.height)
  if (dims) rows.push({ label: 'Dimensions', value: dims })
  if (media.duration_ms !== undefined) rows.push({ label: 'Duration', value: formatDuration(media.duration_ms) })
  const codecs = formatCodecs(media)
  if (codecs) rows.push({ label: 'Codec', value: codecs })
  return rows
}

function RowList({ rows }: { rows: Row[] }) {
  return (
    <dl className="details-rows">
      {rows.map((r) => (
        <div key={r.label} className="details-row" data-testid="details-row">
          <dt>{r.label}</dt>
          <dd data-testid={r.testId}>{r.value}</dd>
        </div>
      ))}
    </dl>
  )
}

function Note({ children }: { children: ReactNode }) {
  return (
    <p className="details-note" role="status" data-testid="details-note">
      <Info size={14} aria-hidden="true" />
      <span>{children}</span>
    </p>
  )
}

/** Why some facts are missing, in one quiet line (or nothing). */
function noteFor(node: NodeSummary, state: DetailsState): string | null {
  if (state.status === 'ready') {
    if (state.response.cached || !node.online) return 'This machine is offline, so this is what was last seen.'
    if (state.response.details === null) return 'More details aren’t available from this machine.'
    return null
  }
  if (state.status === 'error') return node.online ? 'Some details couldn’t be loaded.' : 'This machine is offline, so this is what was last seen.'
  return null
}

function Hero({ node, entry, ready }: { node: NodeSummary; entry: FileEntry; ready: boolean }) {
  const exts = useThumbExtensions()
  const icon = <CategoryIcon category={entry.category} size={56} strokeWidth={1.25} />
  return (
    <div className="details-hero" data-testid="details-thumb">
      {ready && wantsThumb(entry, exts) ? <Thumb node={node.name} entry={entry} fallback={icon} className="thumb details-thumb" /> : icon}
    </div>
  )
}

/** The Details tab for one entry (a selected item, or the folder on screen). */
function SingleDetails({
  node,
  entry,
  state,
  tab,
  onNavigate,
}: {
  node: NodeSummary
  entry: FileEntry
  state: DetailsState
  tab: Tab
  onNavigate?: () => void
}) {
  const settled = useSettled(entry, `${entry.path}\n${entry.size}\n${entry.mtime_ms ?? 0}`)
  const probe = settled.value
  const wantsMedia = settled.ready && node.online && probe.kind === 'file' && (probe.category === 'video' || probe.category === 'audio')
  const info = usePreviewInfo(node.name, probe, wantsMedia && tab === 'details')
  const media = info.status === 'ready' ? mediaRows(info.info.media) : []
  const details = state.status === 'ready' ? state.response.details : null
  const rows = buildRows(node, entry, details, media, onNavigate)
  const note = noteFor(node, state)
  return (
    <>
      <Hero node={node} entry={entry} ready={settled.ready} />
      <RowList rows={rows} />
      {state.status === 'loading' && (
        <div className="details-center is-inline">
          <Spinner label="Loading details" />
        </div>
      )}
      {note && <Note>{note}</Note>}
    </>
  )
}

function MultiDetails({ selection }: { selection: readonly FileEntry[] }) {
  const totals = selectionTotals(selection)
  const rows: Row[] = [{ label: 'Contains', value: describeCounts(totals) }]
  if (totals.files > 0) rows.push({ label: 'Total size', value: `${formatSize(totals.bytes)} (${totals.bytes.toLocaleString()} bytes)` })
  return (
    <>
      <RowList rows={rows} />
      {totals.folders > 0 && <p className="details-note is-plain">Folders aren’t counted in the total size.</p>}
    </>
  )
}

/** Arrow keys, Home and End move between the tabs, as in the ARIA tabs pattern. */
function onTabKey(e: KeyboardEvent<HTMLDivElement>, tab: Tab, setTab: (t: Tab) => void, refs: Record<Tab, HTMLButtonElement | null>) {
  const keys = ['ArrowLeft', 'ArrowRight', 'Home', 'End']
  if (!keys.includes(e.key)) return
  e.preventDefault()
  const i = TABS.findIndex((t) => t.id === tab)
  const next =
    e.key === 'Home' ? 0 : e.key === 'End' ? TABS.length - 1 : (i + (e.key === 'ArrowRight' ? 1 : -1) + TABS.length) % TABS.length
  const id = TABS[next]!.id
  setTab(id)
  refs[id]?.focus()
}

/** Star or Remove from Starred for the item the panel describes. */
function StarToggle({ node, entry }: { node: string; entry: FileEntry }) {
  const { findPin, toggle } = usePins()
  if (entry.kind !== 'dir' && entry.kind !== 'file') return null
  if (entry.kind === 'file' && entry.path === '/') return null
  const starred = findPin(node, entry.path) !== undefined
  const label = starred ? `Remove ${entry.name || node} from Starred` : `Star ${entry.name || node}`
  return (
    <button
      type="button"
      className={`details-close details-star${starred ? ' is-starred' : ''}`}
      aria-label={label}
      aria-pressed={starred}
      title={starred ? 'Remove from Starred' : 'Star'}
      data-testid="details-star"
      onClick={() => void toggle(node, entry.path, entry.kind === 'dir' ? 'dir' : 'file')}
    >
      <Star size={18} aria-hidden="true" fill={starred ? 'currentColor' : 'none'} />
    </button>
  )
}

/** Everything inside the Details pane and the phone sheet: header, thumbnail, tabs and their content. */
export function DetailsPanel({ node, folder, selection, onClose, layout, revision = '' }: DetailsPanelProps) {
  const [tab, setTab] = useState<Tab>('details')
  const tabRefs = useRef<Record<Tab, HTMLButtonElement | null>>({ details: null, activity: null })
  const uid = useId()
  const multi = selection.length > 1
  const single = selection.length === 1 ? selection[0]! : null
  const path = multi ? null : (single?.path ?? folder)
  const version = single ? `${single.size}-${single.mtime_ms ?? 0}` : `folder-${revision}`
  const state = useEntryDetails(node.name, path, version, node.online)

  const fetched = state.status === 'ready' && state.response.entry.path === path ? state.response.entry : null
  const entry = single ? (fetched ?? single) : (fetched ?? placeholderFolder(folder))
  const isRoot = !multi && !single && folder === '/'
  const title = multi ? `${selection.length} items selected` : isRoot ? node.name : entry.name || node.name
  const subject = multi ? null : entry
  // With several items there is no Activity tab: the selected tab falls back to Details.
  const active: Tab = multi ? 'details' : tab
  const activity = useActivity(path === null ? null : `${node.name}:${path}`, active === 'activity')
  const panelId = `${uid}-panel`

  return (
    <div className={`details is-${layout}`} data-testid="details-panel">
      <header className="details-head">
        <span className="details-head-icon">
          {subject ? <CategoryIcon category={subject.category} size={20} /> : <Info size={20} aria-hidden="true" />}
        </span>
        <h2 className="details-title" title={title} data-testid="details-name">
          {title}
        </h2>
        {subject && <StarToggle node={node.name} entry={subject} />}
        <button type="button" className="details-close" aria-label="Close details" data-testid="details-close" onClick={onClose}>
          <X size={18} aria-hidden="true" />
        </button>
      </header>

      {!multi && (
        <div className="details-tabs" role="tablist" aria-label="Details sections" onKeyDown={(e) => onTabKey(e, tab, setTab, tabRefs.current)}>
          {TABS.map((t) => (
            <button
              key={t.id}
              ref={(el) => {
                tabRefs.current[t.id] = el
              }}
              type="button"
              role="tab"
              id={`${uid}-tab-${t.id}`}
              aria-selected={active === t.id}
              aria-controls={panelId}
              tabIndex={active === t.id ? 0 : -1}
              className="details-tab"
              data-testid={`details-tab-${t.id}`}
              onClick={() => setTab(t.id)}
            >
              {t.label}
            </button>
          ))}
        </div>
      )}

      <div
        className="details-body"
        id={panelId}
        role={multi ? undefined : 'tabpanel'}
        aria-labelledby={multi ? undefined : `${uid}-tab-${active}`}
        data-testid="details-body"
      >
        {multi ? (
          <MultiDetails selection={selection} />
        ) : active === 'details' ? (
          <SingleDetails node={node} entry={entry} state={state} tab={active} onNavigate={layout === 'sheet' ? onClose : undefined} />
        ) : (
          <ActivityList node={node.name} path={path ?? '/'} state={activity} />
        )}
      </div>
    </div>
  )
}
