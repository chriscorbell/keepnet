import { FolderOpen, MoreVertical, Star } from 'lucide-react'
import { useRef, type KeyboardEvent, type MouseEvent } from 'react'
import { browseHref } from '../../api/urls'
import { formatDate, formatRelative, formatSize } from '../../app/format'
import { baseName, parentPath } from '../../app/paths'
import type { LargestFile, NodeSummary } from '../../proto/generated'
import { Link } from '../../ui/Link'
import type { MenuPoint } from '../browser/EntryMenu'
import { CategoryIcon } from '../browser/icons'
import { Thumb, wantsThumb } from '../preview/Thumb'
import { rowKey } from './largest'

/** Why a row is dimmed, or null when its machine is online. */
export function reasonOf(row: LargestFile, node: NodeSummary | undefined): string | null {
  if (!node) return row.online ? null : `${row.node} is offline`
  if (node.online) return null
  return node.revoked ? `${row.node} is revoked` : `${row.node} is offline`
}

/** "node-a is offline" -> "Offline", for the machine column (the full sentence is the row's tooltip). */
function shortReason(reason: string, node: string): string {
  const short = reason.startsWith(`${node} is `) ? reason.slice(node.length + 4) : reason
  return short.charAt(0).toUpperCase() + short.slice(1)
}

interface Props {
  rows: readonly LargestFile[]
  nodes: readonly NodeSummary[]
  selectedKey: string | null
  now: number
  /** Extensions the hub can thumbnail, or null while that's unknown. */
  thumbs: ReadonlySet<string> | null
  /** A tap opens the file (a phone or touch screen); with a mouse a click only selects. */
  tapOpens: boolean
  isStarred: (row: LargestFile) => boolean
  /** The row whose actions menu is open (its "⋯" button shows as pressed). */
  menuKey: string | null
  /** Opens the actions menu of a row: under its "⋯" button (`anchor`) or at the pointer (`at`). The page renders the menu, outside the list. */
  onMenu: (row: LargestFile, anchor: HTMLElement | null, at: MenuPoint | null) => void
  /** Select without opening: a click, an arrow key. */
  onSelect: (row: LargestFile) => void
  /** Open in quick look: double-click, Enter, a tap. */
  onOpen: (row: LargestFile) => void
  onToggleStar: (row: LargestFile) => void
  onTrash: (row: LargestFile) => void
}

interface RowProps extends Omit<Props, 'rows' | 'nodes' | 'selectedKey'> {
  row: LargestFile
  index: number
  node: NodeSummary | undefined
  selected: boolean
  /** This file's size as a share of the biggest one listed (0..1). */
  share: number
}

function Row({ row, index, node, selected, share, now, thumbs, tapOpens, isStarred, menuKey, onMenu, onSelect, onOpen, onToggleStar, onTrash }: RowProps) {
  const root = useRef<HTMLLIElement>(null)
  const { entry } = row
  const dir = parentPath(entry.path)
  const reason = reasonOf(row, node)
  const starred = isStarred(row)
  const icon = <CategoryIcon category={entry.category} size={22} strokeWidth={1.5} />

  const onClick = (e: MouseEvent) => {
    // The folder link and the menu do their own thing.
    if ((e.target as Element).closest('a, .st-menu')) return
    onSelect(row)
    if (tapOpens && !e.shiftKey && !e.ctrlKey && !e.metaKey) onOpen(row)
  }
  const onKeyDown = (e: KeyboardEvent) => {
    if (e.ctrlKey || e.metaKey || e.altKey || (e.target as Element).closest('.st-menu')) return
    if (e.key === 'Enter' || e.key === ' ') {
      e.preventDefault()
      onSelect(row)
      onOpen(row)
    } else if (e.key === 'Delete' || ((e.key === 's' || e.key === 'S') && !e.shiftKey)) {
      e.preventDefault()
      // A held key must not trash or star again and again.
      if (e.repeat) return
      onSelect(row)
      if (e.key === 'Delete') onTrash(row)
      else onToggleStar(row)
    }
  }
  // A right-click opens the same menu as the "⋯" button, at the pointer (the menu key: under the row).
  const onContextMenu = (e: MouseEvent) => {
    if (e.shiftKey) return // Shift+right-click keeps the browser's menu.
    e.preventDefault()
    onSelect(row)
    const box = root.current?.getBoundingClientRect()
    const keyboard = e.clientX === 0 && e.clientY === 0 && box
    onMenu(row, null, keyboard ? { x: box.left + 24, y: box.bottom } : { x: e.clientX, y: e.clientY })
  }

  return (
    <li
      ref={root}
      className={`st-row${selected ? ' is-selected' : ''}${reason ? ' is-dim' : ''}`}
      data-testid="storage-row"
      data-node={row.node}
      data-path={entry.path}
      data-size={entry.size}
      data-index={index}
      onClick={onClick}
      onDoubleClick={(e) => {
        if (!(e.target as Element).closest('a, .st-menu')) onOpen(row)
      }}
      onContextMenu={onContextMenu}
    >
      <button
        type="button"
        className="st-open"
        aria-pressed={selected}
        title={reason ? `${row.node}:${entry.path}\n${reason}` : `${row.node}:${entry.path}`}
        onKeyDown={onKeyDown}
      >
        <span className="st-thumb">{wantsThumb(entry, thumbs) ? <Thumb node={row.node} entry={entry} fallback={icon} /> : icon}</span>
        <span className="st-name">
          <span className="st-title" data-testid="storage-name">
            {entry.name}
          </span>
          {starred && <Star size={13} fill="currentColor" className="st-star" aria-label="Starred" data-testid="star-badge" />}
        </span>
      </button>
      <span className="st-machine" data-testid="storage-machine">
        <span className={`dot${row.online && !reason ? ' is-online' : ''}`} aria-hidden="true" />
        <span className="st-machine-name">{row.node}</span>
        {reason && (
          <span className="st-reason" data-testid="storage-reason" title={reason}>
            {shortReason(reason, row.node)}
          </span>
        )}
      </span>
      <Link
        href={browseHref(row.node, dir)}
        className="st-folder"
        title={`Show in folder\n${dir}`}
        aria-label={`Show ${entry.name} in its folder`}
        data-testid="storage-folder-link"
      >
        <FolderOpen size={14} aria-hidden="true" />
        <span>{baseName(dir) || row.node}</span>
      </Link>
      <span className="st-size" data-testid="storage-size" title={`${entry.size.toLocaleString()} bytes`}>
        <span>{formatSize(entry.size)}</span>
        <span className="st-size-bar" aria-hidden="true">
          <span style={{ width: `${Math.max(2, share * 100)}%` }} />
        </span>
      </span>
      <span className="st-when" title={formatDate(entry.mtime_ms)} data-testid="storage-when">
        {entry.mtime_ms === undefined ? '—' : formatRelative(entry.mtime_ms, now)}
      </span>
      <span className="st-menu">
        <button
          type="button"
          className="menu-trigger st-menu-trigger"
          aria-label={`Actions for ${entry.name}`}
          aria-haspopup="menu"
          aria-expanded={menuKey === rowKey(row)}
          data-testid="storage-row-menu"
          onClick={(e) => onMenu(row, e.currentTarget, null)}
        >
          <MoreVertical size={18} aria-hidden="true" />
        </button>
      </span>
    </li>
  )
}

/** The largest files as rows: thumbnail and name, machine, folder, size and date. The arrow keys move between rows. */
export function LargestList({ rows, nodes, selectedKey, ...rest }: Props) {
  const list = useRef<HTMLUListElement>(null)
  const biggest = rows.reduce((m, r) => Math.max(m, r.entry.size), 0)

  const onKeyDown = (e: KeyboardEvent<HTMLUListElement>) => {
    if (e.defaultPrevented || e.ctrlKey || e.metaKey || e.altKey) return
    const target = e.target instanceof Element ? e.target : null
    if (!target?.closest('.st-open')) return
    const at = Number(target.closest<HTMLElement>('.st-row')?.dataset.index ?? -1)
    if (at < 0) return
    const last = rows.length - 1
    const jumps: Record<string, number> = { ArrowDown: at + 1, ArrowUp: at - 1, PageDown: at + 8, PageUp: at - 8, Home: 0, End: last }
    const to = jumps[e.key]
    if (to === undefined) return
    e.preventDefault()
    const next = Math.max(0, Math.min(last, to))
    const row = rows[next]
    if (!row || next === at) return
    rest.onSelect(row)
    const button = list.current?.querySelector<HTMLElement>(`.st-row[data-index="${next}"] .st-open`)
    button?.focus()
    button?.scrollIntoView?.({ block: 'nearest' })
  }

  return (
    <ul ref={list} className="st-list" aria-label="Largest files" data-testid="storage-largest" onKeyDown={onKeyDown}>
      {rows.map((row, i) => (
        <Row
          key={rowKey(row)}
          row={row}
          index={i}
          node={nodes.find((n) => n.name === row.node)}
          selected={rowKey(row) === selectedKey}
          share={biggest > 0 ? row.entry.size / biggest : 0}
          {...rest}
        />
      ))}
    </ul>
  )
}
