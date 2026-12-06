import { Clock, Compass, Menu as MenuIcon, Pin, Plus, SearchX, Trash2 } from 'lucide-react'
import { lazy, Suspense, useEffect, useState, type ReactNode } from 'react'
import { browseHref } from './api/urls'
import { navigate, useLocationKey, useRoute } from './app/location'
import { AuthGate, useSession } from './features/auth/session'
import { BrowserPage } from './features/browser/BrowserPage'
import { NodesProvider, useNodes } from './features/nodes/nodes'
import { Sidebar } from './features/nodes/Sidebar'
import { SearchIconButton, SearchProvider } from './features/search/SearchProvider'
import { VolumeBars } from './features/nodes/VolumeBars'
import { EmptyState } from './ui/EmptyState'
import { Link } from './ui/Link'
import { Spinner } from './ui/Spinner'
import { useDocumentTitle } from './ui/hooks'
import './styles/app.css'

const AdminPage = lazy(() => import('./features/admin/AdminPage'))
const UploadProbe = lazy(() => import('./dev/UploadProbe'))

function Placeholder({ title, icon }: { title: string; icon: typeof Pin }) {
  useDocumentTitle(`${title} — Keepnet`)
  return (
    <EmptyState icon={icon} title={title} testId="placeholder">
      <p>Coming in a later version.</p>
    </EmptyState>
  )
}

function NotFound() {
  useDocumentTitle('Not found — Keepnet')
  return (
    <EmptyState icon={SearchX} title="Page not found" testId="not-found">
      <p>There is nothing at this address.</p>
      <Link href="/">Go home</Link>
    </EmptyState>
  )
}

/** `/`: jump to the first online node, or list all nodes. */
function Home() {
  const { nodes, status } = useNodes()
  useDocumentTitle('Keepnet')
  const firstOnline = nodes.find((n) => n.online)

  useEffect(() => {
    if (firstOnline) navigate(browseHref(firstOnline.name, '/'), { replace: true })
  }, [firstOnline])

  if (status === 'loading' || firstOnline) {
    return (
      <div className="pane-center">
        <Spinner />
      </div>
    )
  }
  if (nodes.length === 0) {
    return (
      <EmptyState icon={Compass} title="No nodes yet" testId="home-empty">
        <p>Install the agent on a machine and join it to this hub to see its files here.</p>
        <Link href="/admin" className="btn btn-primary btn-md">
          <Plus size={16} aria-hidden="true" />
          Add a node
        </Link>
      </EmptyState>
    )
  }
  return (
    <div className="page">
      <h1>Nodes</h1>
      <p className="muted">Every node is offline right now. You can still browse and search what's in the index.</p>
      <ul className="node-cards">
        {nodes.map((n) => (
          <li key={n.id} className="node-card">
            <Link href={browseHref(n.name, '/')}>
              <strong>{n.name}</strong>
              <span className="muted">{n.revoked ? 'revoked' : 'offline'}</span>
            </Link>
            <VolumeBars node={n.name} volumes={n.volumes} />
          </li>
        ))}
      </ul>
    </div>
  )
}

function Routes() {
  const route = useRoute()
  const { devMode } = useSession()
  let page: ReactNode
  switch (route.name) {
    case 'home':
      page = <Home />
      break
    case 'browse':
      page = <BrowserPage node={route.node} path={route.path} />
      break
    case 'admin':
      page = <AdminPage />
      break
    case 'devUploadProbe':
      page = devMode ? <UploadProbe /> : <NotFound />
      break
    case 'pinned':
      page = <Placeholder title="Pinned" icon={Pin} />
      break
    case 'recent':
      page = <Placeholder title="Recent" icon={Clock} />
      break
    case 'trash':
      page = <Placeholder title="Trash" icon={Trash2} />
      break
    case 'notFound':
      page = <NotFound />
      break
  }
  return (
    <Suspense
      fallback={
        <div className="pane-center">
          <Spinner />
        </div>
      }
    >
      {page}
    </Suspense>
  )
}

function Shell() {
  const route = useRoute()
  const locationKey = useLocationKey()
  // The drawer closes by itself when the location changes.
  const [openAt, setOpenAt] = useState<string | null>(null)
  const drawerOpen = openAt === locationKey

  return (
    <div className={`app${drawerOpen ? ' drawer-open' : ''}`}>
      <header className="mobilebar">
        <button type="button" className="icon-btn" aria-label="Open menu" aria-expanded={drawerOpen} onClick={() => setOpenAt(locationKey)}>
          <MenuIcon size={20} aria-hidden="true" />
        </button>
        <span className="mobilebar-title">Keepnet</span>
        <SearchIconButton className="icon-btn mobilebar-search" />
      </header>
      <Sidebar route={route} onClose={() => setOpenAt(null)} />
      <div className="drawer-backdrop" onClick={() => setOpenAt(null)} />
      <main className="main" id="main">
        <Routes />
      </main>
    </div>
  )
}

export default function App() {
  return (
    <AuthGate>
      <NodesProvider>
        <SearchProvider>
          <Shell />
        </SearchProvider>
      </NodesProvider>
    </AuthGate>
  )
}
