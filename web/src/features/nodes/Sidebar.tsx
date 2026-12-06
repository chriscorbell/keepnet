import { Clock, Pin, Settings2, Sun, Moon, Trash2, Layers, X } from 'lucide-react'
import { browseHref } from '../../api/urls'
import { useTheme } from '../../app/theme'
import { formatRelative } from '../../app/format'
import type { Route } from '../../app/router'
import { Link } from '../../ui/Link'
import { useNow } from '../../ui/hooks'
import { AccountMenu } from '../auth/AccountMenu'
import { SearchButton } from '../search/SearchProvider'
import { useNodes } from './nodes'
import { VolumeBars } from './VolumeBars'
import './sidebar.css'

function Placeholder({ icon, label }: { icon: React.ReactNode; label: string }) {
  return (
    <span className="side-link is-disabled" aria-disabled="true" title="Coming in a later version">
      {icon}
      <span>{label}</span>
    </span>
  )
}

export function Sidebar({ route, onClose }: { route: Route; onClose: () => void }) {
  const { nodes, status, error } = useNodes()
  const [theme, setTheme] = useTheme()
  const now = useNow()
  const activeNode = route.name === 'browse' ? route.node : null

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

      <SearchButton className="search-btn" />

      <div className="side-scroll">
        <h2 className="side-heading">Nodes</h2>
        {status === 'loading' && <p className="side-note">Loading nodes…</p>}
        {status === 'error' && <p className="side-note is-error">{error}</p>}
        {status === 'ready' && nodes.length === 0 && (
          <p className="side-note">
            No nodes yet. <Link href="/admin">Add one</Link> to get started.
          </p>
        )}
        <ul className="node-list">
          {nodes.map((n) => (
            <li key={n.id} className={n.online ? '' : 'is-offline'}>
              <Link
                href={browseHref(n.name, '/')}
                className="node-item"
                data-testid="node-item"
                data-node={n.name}
                data-online={n.online ? 'true' : 'false'}
                aria-current={activeNode === n.name ? 'page' : undefined}
              >
                <span className={`dot ${n.online ? 'is-online' : ''}`} role="img" aria-label={n.online ? 'Online' : 'Offline'} />
                <span className="node-name">{n.name}</span>
                {!n.online && (
                  <span className="node-seen" title={n.revoked ? 'Credential revoked' : undefined}>
                    {n.revoked ? 'revoked' : formatRelative(n.last_seen_ms, now)}
                  </span>
                )}
              </Link>
              <VolumeBars node={n.name} volumes={n.volumes} />
            </li>
          ))}
        </ul>

        <h2 className="side-heading">Library</h2>
        <div className="side-links">
          <Placeholder icon={<Pin size={16} aria-hidden="true" />} label="Pinned" />
          <Placeholder icon={<Clock size={16} aria-hidden="true" />} label="Recent" />
          <Placeholder icon={<Trash2 size={16} aria-hidden="true" />} label="Trash" />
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
      </div>
    </nav>
  )
}
