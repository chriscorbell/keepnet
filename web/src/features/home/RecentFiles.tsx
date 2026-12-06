import { Download, Eye, FolderOpen, MoreVertical } from 'lucide-react'
import { useRef, type KeyboardEvent, type MouseEvent } from 'react'
import { browseHref, rawHref } from '../../api/urls'
import { formatRelative } from '../../app/format'
import { navigate } from '../../app/location'
import { baseName, parentPath } from '../../app/paths'
import type { NodeSummary, RecentItem } from '../../proto/generated'
import { Link } from '../../ui/Link'
import { Menu, type MenuItem } from '../../ui/Menu'
import { triggerDownload } from '../browser/download'
import { CategoryIcon } from '../browser/icons'
import { recordRecent } from '../library/api'
import { Thumb, wantsThumb } from '../preview/Thumb'
import { itemKey, type RecentEntries } from './recentEntries'

interface Props {
  items: readonly RecentItem[]
  nodes: readonly NodeSummary[]
  entries: RecentEntries
  selectedKey: string | null
  now: number
  /** Extensions the hub can thumbnail, or null while that's unknown. */
  thumbs: ReadonlySet<string> | null
  /** A tap opens the file (a phone or touch screen); with a mouse a click only selects. */
  tapOpens: boolean
  /** Select without opening: a click, an arrow key. */
  onSelect: (item: RecentItem) => void
  /** Open in quick look: double-click, Enter, a tap, the menu. */
  onOpen: (item: RecentItem) => void
  /** Escape while a card has the keyboard. */
  onEscape: () => void
}

/** Why a card is dimmed, or null when it isn't. */
function reasonOf(item: RecentItem, node: NodeSummary | undefined, gone: boolean): string | null {
  if (gone) return `No longer on ${item.node}`
  if (!node) return `${item.node} was removed`
  if (!node.online) return node.revoked ? `${item.node} is revoked` : `${item.node} is offline`
  return null
}

interface CardProps extends Omit<Props, 'items' | 'nodes' | 'entries' | 'selectedKey' | 'onEscape'> {
  item: RecentItem
  index: number
  node: NodeSummary | undefined
  entries: RecentEntries
  selected: boolean
}

function RecentCard({ item, index, node, entries, selected, now, thumbs, tapOpens, onSelect, onOpen }: CardProps) {
  const root = useRef<HTMLLIElement>(null)
  const dir = parentPath(item.path)
  const gone = entries.isGone(item)
  const reason = reasonOf(item, node, gone)
  const entry = entries.entryOf(item)
  const icon = <CategoryIcon category={item.category} size={40} strokeWidth={1.25} />
  const online = !!node?.online && !gone

  const menuItems: MenuItem[] = [
    { label: 'Quick look', icon: <Eye size={16} aria-hidden="true" />, onSelect: () => onOpen(item) },
    { label: 'Show in folder', icon: <FolderOpen size={16} aria-hidden="true" />, onSelect: () => navigate(browseHref(item.node, dir)) },
  ]
  if (online) {
    menuItems.push({
      label: 'Download',
      icon: <Download size={16} aria-hidden="true" />,
      onSelect: () => {
        triggerDownload(rawHref(item.node, item.path, { download: true }), item.name)
        recordRecent(item.node, item.path, 'downloaded')
      },
    })
  }

  const onClick = (e: MouseEvent) => {
    onSelect(item)
    if (tapOpens && !e.shiftKey && !e.ctrlKey && !e.metaKey) onOpen(item)
  }
  const onKeyDown = (e: KeyboardEvent) => {
    if (e.key === 'Enter' && !e.shiftKey && !e.altKey) {
      e.preventDefault()
      onSelect(item)
      onOpen(item)
    }
  }
  // A right-click opens the same menu as the "⋯" button, next to the card.
  const onContextMenu = (e: MouseEvent) => {
    if (e.shiftKey) return // Shift+right-click keeps the browser's menu.
    e.preventDefault()
    onSelect(item)
    root.current?.querySelector<HTMLButtonElement>('.menu-trigger')?.click()
  }

  return (
    <li
      ref={root}
      className={`rc${selected ? ' is-selected' : ''}${reason ? ' is-dim' : ''}`}
      data-testid="recent-card"
      data-node={item.node}
      data-path={item.path}
      data-index={index}
      onContextMenu={onContextMenu}
    >
      <button
        type="button"
        className="rc-open"
        aria-pressed={selected}
        title={reason ? `${item.node}:${item.path}\n${reason}` : `${item.node}:${item.path}`}
        onClick={onClick}
        onDoubleClick={() => onOpen(item)}
        onKeyDown={onKeyDown}
      >
        <span className="rc-thumb">
          {entry && wantsThumb(entry, thumbs) ? <Thumb node={item.node} entry={entry} fallback={icon} /> : icon}
        </span>
        <span className="rc-name">
          <CategoryIcon category={item.category} size={16} />
          <span className="rc-title">{item.name}</span>
        </span>
      </button>
      <div className="rc-foot">
        <Link
          href={browseHref(item.node, dir)}
          className="rc-folder"
          title="Show in folder"
          aria-label={`Show ${item.name} in its folder`}
          data-testid="recent-folder-link"
        >
          <FolderOpen size={13} aria-hidden="true" />
          <span>{baseName(dir) || item.node}</span>
        </Link>
        <span className="rc-when" data-testid="recent-when">
          {reason ?? `${item.node} · ${formatRelative(item.at_ms, now)}`}
        </span>
      </div>
      <Menu
        className="rc-menu"
        label={`Actions for ${item.name}`}
        align="end"
        trigger={<MoreVertical size={18} aria-hidden="true" />}
        items={menuItems}
      />
    </li>
  )
}

/** How many cards share the first row, read from where they landed. */
function columnsOf(list: HTMLElement): number {
  const cards = [...list.children] as HTMLElement[]
  const first = cards[0]
  if (!first) return 1
  let n = 0
  for (const c of cards) {
    if (c.offsetTop !== first.offsetTop) break
    n++
  }
  return Math.max(1, n)
}

/** Recent files across every machine, as cards with thumbnails (rows on a phone). */
export function RecentFiles({ items, nodes, entries, selectedKey, now, thumbs, tapOpens, onSelect, onOpen, onEscape }: Props) {
  const list = useRef<HTMLUListElement>(null)

  const onKeyDown = (e: KeyboardEvent<HTMLUListElement>) => {
    if (e.defaultPrevented || e.ctrlKey || e.metaKey || e.altKey) return
    const target = e.target instanceof Element ? e.target : null
    if (e.key === 'Escape') {
      onEscape()
      return
    }
    // The keys of the "⋯" menu stay with it.
    if (!target?.closest('.rc-open')) return
    const li = target.closest<HTMLElement>('.rc')
    const at = Number(li?.dataset.index ?? -1)
    if (at < 0 || !list.current) return
    const last = items.length - 1
    const cols = columnsOf(list.current)
    const jumps: Record<string, number> = {
      ArrowRight: at + 1,
      ArrowLeft: at - 1,
      ArrowDown: at + cols,
      ArrowUp: at - cols,
      Home: 0,
      End: last,
    }
    const to = jumps[e.key]
    if (to === undefined) return
    e.preventDefault()
    const next = Math.max(0, Math.min(last, to))
    const item = items[next]
    if (!item || next === at) return
    onSelect(item)
    list.current.querySelector<HTMLElement>(`.rc[data-index="${next}"] .rc-open`)?.focus()
  }

  return (
    // Focus moves between the card buttons with the arrow keys (handled here, for all of them).
    <ul ref={list} className="home-recent" aria-label="Recent files" data-testid="recent-grid" onKeyDown={onKeyDown}>
      {items.map((item, i) => (
        <RecentCard
          key={itemKey(item)}
          item={item}
          index={i}
          node={nodes.find((n) => n.name === item.node)}
          entries={entries}
          selected={itemKey(item) === selectedKey}
          now={now}
          thumbs={thumbs}
          tapOpens={tapOpens}
          onSelect={onSelect}
          onOpen={onOpen}
        />
      ))}
    </ul>
  )
}
