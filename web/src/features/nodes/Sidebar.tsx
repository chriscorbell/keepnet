import { Activity, ChevronRight, HardDrive, Settings2, Sun, Moon, Trash2, Layers, X } from 'lucide-react'
import { useCallback, useId, useState } from 'react'
import { browseHref, openFileHref } from '../../api/urls'
import { usePrefs } from '../../app/prefs'
import { useTheme } from '../../app/theme'
import { formatRelative } from '../../app/format'
import type { Route } from '../../app/router'
import type { NodeSummary, Pin } from '../../proto/generated'
import { Link } from '../../ui/Link'
import { useNow, usePhone } from '../../ui/hooks'
import { AccountMenu } from '../auth/AccountMenu'
import { useSession } from '../auth/session'
import { SourceLink } from '../auth/SourceLink'
import { CategoryIcon } from '../browser/icons'
import { NewButton } from '../browser/NewMenu'
import { useDropTarget } from '../fileops/dnd'
import { usePins } from '../library/pins'
import { useRecent } from '../library/recent'
import { SearchButton } from '../search/SearchProvider'
import { readExpanded, writeExpanded } from './expanded'
import { useNodes } from './nodes'
import { PLACE_ICONS, placeAt, placesOf, type PlaceLink } from './places'
import { startPathOf } from './startFolder'
import { VolumeBars } from './VolumeBars'
import './sidebar.css'

const RECENT_IN_SIDEBAR = 6

/** A place under a machine: a link to its folder, and a drop target like the machine itself. */
function PlaceItem({ node, place, current }: { node: string; place: PlaceLink; current: boolean }) {
  const drop = useDropTarget({ node, dir: place.path })
  const Icon = PLACE_ICONS[place.kind]
  return (
    <li>
      <Link
        href={browseHref(node, place.path)}
        className={`side-link place-link${drop.state === 'idle' ? '' : ` is-drop-${drop.state}`}`}
        data-testid="place-item"
        data-place-kind={place.kind}
        aria-current={current ? 'page' : undefined}
        title={drop.state === 'invalid' ? (drop.reason ?? undefined) : place.path}
        {...drop.handlers}
      >
        <Icon size={16} aria-hidden="true" />
        <span className="side-link-name">{place.name}</span>
      </Link>
    </li>
  )
}

interface NodeItemProps {
  n: NodeSummary
  /** The folder on screen when it is on this node, else null. */
  openPath: string | null
  now: number
  expanded: boolean
  onToggle: (name: string, expanded: boolean) => void
}

/** A machine in the list (it opens at its start folder; also a drop target for items dragged from a folder on the same node) with its places beneath. */
function NodeItem({ n, openPath, now, expanded, onToggle }: NodeItemProps) {
  const prefs = usePrefs()
  const start = startPathOf(n, prefs)
  const drop = useDropTarget({ node: n.name, dir: start })
  const listId = useId()
  const places = placesOf(n)
  const active = openPath !== null
  // The machine is the current item unless the folder on screen is one of its places and that
  // place's row is showing.
  const current = active && (!expanded || places.length === 0 || !placeAt(places, openPath))
  return (
    <li className={n.online ? '' : 'is-offline'}>
      <div className="node-row">
        {places.length > 0 ? (
          <button
            type="button"
            className={`node-chevron${expanded ? ' is-open' : ''}`}
            aria-expanded={expanded}
            aria-controls={expanded ? listId : undefined}
            aria-label={`Places on ${n.name}`}
            data-testid="node-chevron"
            onClick={() => onToggle(n.name, !expanded)}
          >
            <ChevronRight size={16} aria-hidden="true" />
          </button>
        ) : (
          <span className="node-chevron-spacer" aria-hidden="true" />
        )}
        <Link
          href={browseHref(n.name, start)}
          className={`node-item${drop.state === 'idle' ? '' : ` is-drop-${drop.state}`}`}
          data-testid="node-item"
          data-node={n.name}
          data-online={n.online ? 'true' : 'false'}
          aria-current={current ? 'page' : undefined}
          title={drop.state === 'invalid' ? (drop.reason ?? undefined) : undefined}
          {...drop.handlers}
        >
          <span className={`dot ${n.online ? 'is-online' : ''}`} role="img" aria-label={n.online ? 'Online' : 'Offline'} />
          <span className="node-name">{n.name}</span>
          {!n.online && (
            <span className="node-seen" title={n.revoked ? 'Credential revoked' : undefined}>
              {n.revoked ? 'revoked' : formatRelative(n.last_seen_ms, now)}
            </span>
          )}
        </Link>
      </div>
      <VolumeBars node={n.name} volumes={n.volumes} />
      {expanded && places.length > 0 && (
        <ul id={listId} className="place-list" aria-label={`Places on ${n.name}`} data-testid="place-list" data-node={n.name}>
          {places.map((p) => (
            <PlaceItem key={p.path} node={n.name} place={p} current={openPath !== null && placeAt(places, openPath) === p} />
          ))}
        </ul>
      )}
    </li>
  )
}

/** A starred folder or file: a link, its node in muted text, a remove button on hover. Folders are drop targets; files aren't. */
function StarredItem({ pin, active, onRemove }: { pin: Pin; active: boolean; onRemove: (id: number) => void }) {
  const isDir = pin.kind === 'dir'
  const drop = useDropTarget(isDir ? { node: pin.node, dir: pin.path } : null)
  return (
    <li className="pin-item">
      <Link
        href={isDir ? browseHref(pin.node, pin.path) : openFileHref(pin.node, pin.path)}
        className={`side-link${drop.state === 'idle' ? '' : ` is-drop-${drop.state}`}`}
        data-testid="starred-item"
        data-kind={pin.kind}
        aria-current={active ? 'page' : undefined}
        title={drop.state === 'invalid' ? (drop.reason ?? undefined) : `${pin.node}:${pin.path}`}
        {...drop.handlers}
      >
        <CategoryIcon category={isDir ? 'folder' : pin.category} size={16} />
        <span className="side-link-name">{pin.name}</span>
        <span className="side-link-node">{pin.node}</span>
      </Link>
      <button
        type="button"
        className="icon-btn pin-x"
        aria-label={`Remove ${pin.name} from Starred`}
        title="Remove from Starred"
        onClick={() => onRemove(pin.id)}
      >
        <X size={14} aria-hidden="true" />
      </button>
    </li>
  )
}

export function Sidebar({ route, onClose }: { route: Route; onClose: () => void }) {
  const { nodes, status, error } = useNodes()
  const [theme, setTheme] = useTheme()
  const now = useNow()
  const phone = usePhone()
  const [opened, setOpened] = useState(readExpanded)
  const toggle = useCallback((name: string, open: boolean) => {
    setOpened((prev) => {
      const next = { ...prev, [name]: open }
      writeExpanded(next)
      return next
    })
  }, [])
  const { pins, unpin } = usePins()
  const recent = useRecent(RECENT_IN_SIDEBAR)
  const { version, sourceUrl } = useSession()

  return (
    <nav className="sidebar" aria-label="Sidebar">
      <div className="side-head">
        <Link href="/" className="brand" aria-label="Keepnet home">
          <Layers size={20} aria-hidden="true" />
          <span>Keepnet</span>
        </Link>
        <button type="button" className="icon-btn side-close" aria-label="Close menu" onClick={onClose}>
          <X size={18} aria-hidden="true" />
        </button>
      </div>

      <div className="side-new">
        <NewButton variant="sidebar" />
      </div>

      {/* On a desktop the header's search field is the way in; the drawer on a phone keeps a button. */}
      {phone && <SearchButton className="search-btn" />}

      <div className="side-scroll">
        <h2 className="side-heading">Machines</h2>
        {status === 'loading' && <p className="side-note">Loading machines…</p>}
        {status === 'error' && <p className="side-note is-error">{error}</p>}
        {status === 'ready' && nodes.length === 0 && (
          <p className="side-note">
            No machines yet. <Link href="/admin">Add one</Link> to get started.
          </p>
        )}
        <ul className="node-list">
          {nodes.map((n) => (
            <NodeItem
              key={n.id}
              n={n}
              openPath={route.name === 'browse' && route.node === n.name ? route.path : null}
              now={now}
              expanded={opened[n.name] ?? (route.name === 'browse' && route.node === n.name)}
              onToggle={toggle}
            />
          ))}
        </ul>

        {pins.length > 0 && (
          <>
            <h2 className="side-heading">
              <Link href="/starred" className="side-heading-link">
                Starred
              </Link>
            </h2>
            <ul className="side-items" data-testid="sidebar-starred">
              {pins.map((p) => (
                <StarredItem
                  key={p.id}
                  pin={p}
                  active={p.kind === 'dir' && route.name === 'browse' && route.node === p.node && route.path === p.path}
                  onRemove={(id) => void unpin(id)}
                />
              ))}
            </ul>
          </>
        )}

        {recent.items.length > 0 && (
          <>
            <h2 className="side-heading side-heading-row">
              <span>Recent</span>
              <Link href="/recent" className="side-more" aria-current={route.name === 'recent' ? 'page' : undefined}>
                Show all
              </Link>
            </h2>
            <ul className="side-items" data-testid="sidebar-recent">
              {recent.items.map((r) => (
                <li key={`${r.node}\n${r.path}`}>
                  <Link href={openFileHref(r.node, r.path)} className="side-link" title={`${r.node}:${r.path}`}>
                    <CategoryIcon category={r.category} size={16} />
                    <span className="side-link-name">{r.name}</span>
                    <span className="side-link-node">{r.node}</span>
                  </Link>
                </li>
              ))}
            </ul>
          </>
        )}

        <h2 className="side-heading">Library</h2>
        <div className="side-links">
          <Link href="/storage" className="side-link" aria-current={route.name === 'storage' ? 'page' : undefined} data-testid="sidebar-storage">
            <HardDrive size={16} aria-hidden="true" />
            <span>Storage</span>
          </Link>
          <Link href="/trash" className="side-link" aria-current={route.name === 'trash' ? 'page' : undefined}>
            <Trash2 size={16} aria-hidden="true" />
            <span>Trash</span>
          </Link>
          <Link href="/audit" className="side-link" aria-current={route.name === 'audit' ? 'page' : undefined}>
            <Activity size={16} aria-hidden="true" />
            <span>Activity</span>
          </Link>
        </div>
      </div>

      <div className="side-foot">
        <Link href="/admin" className="side-link" aria-current={route.name === 'admin' ? 'page' : undefined}>
          <Settings2 size={16} aria-hidden="true" />
          <span>Admin</span>
        </Link>
        <div className="side-foot-row">
          <AccountMenu />
          <button
            type="button"
            className="icon-btn"
            aria-label="Toggle theme"
            title={theme === 'dark' ? 'Switch to light theme' : 'Switch to dark theme'}
            onClick={() => setTheme(theme === 'dark' ? 'light' : 'dark')}
          >
            {theme === 'dark' ? <Sun size={16} aria-hidden="true" /> : <Moon size={16} aria-hidden="true" />}
          </button>
        </div>
        <SourceLink className="is-sidebar" version={version} sourceUrl={sourceUrl} />
      </div>
    </nav>
  )
}
