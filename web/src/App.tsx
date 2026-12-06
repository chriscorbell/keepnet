import { Compass, Menu as MenuIcon, Plus, SearchX } from 'lucide-react'
import { lazy, Suspense, useEffect, useState, type ReactNode } from 'react'
import { browseHref } from './api/urls'
import { navigate, useLocationKey, useRoute } from './app/location'
import { usePrefsSync } from './app/prefs'
import { AuthGate } from './features/auth/session'
import { BrowserPage } from './features/browser/BrowserPage'
import { FileOpsProvider } from './features/fileops/FileOpsProvider'
import { writeBlockReason } from './features/fileops/permissions'
import { NodesProvider, useNodes } from './features/nodes/nodes'
import { Sidebar } from './features/nodes/Sidebar'
import { SearchIconButton, SearchProvider } from './features/search/SearchProvider'
import { TransferPanel } from './features/transfers/TransferPanel'
import { TransferProvider } from './features/transfers/TransferProvider'
import { UploadDropZone, type UploadTarget } from './features/upload/UploadDropZone'
import { VolumeBars } from './features/nodes/VolumeBars'
import { EmptyState } from './ui/EmptyState'
import { Link } from './ui/Link'
import { Spinner } from './ui/Spinner'
import { useDocumentTitle } from './ui/hooks'
import './styles/app.css'

const AdminPage = lazy(() => import('./features/admin/AdminPage'))
const PinnedPage = lazy(() => import('./features/library/PinnedPage'))
const RecentPage = lazy(() => import('./features/library/RecentPage'))
const TrashPage = lazy(() => import('./features/trash/TrashPage'))
const AuditPage = lazy(() => import('./features/audit/AuditPage'))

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
    case 'pinned':
      page = <PinnedPage />
      break
    case 'recent':
      page = <RecentPage />
      break
    case 'trash':
      page = <TrashPage />
      break
    case 'audit':
      page = <AuditPage />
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

/** Where dropped desktop files would go: the folder on screen, or nowhere off the browse pages. */
function useUploadTarget(): UploadTarget | null {
  const route = useRoute()
  const { nodes } = useNodes()
  if (route.name !== 'browse') return null
  const summary = nodes.find((n) => n.name === route.node)
  return { node: route.node, dir: route.path, disabledReason: writeBlockReason(summary, route.path) }
}

function Shell() {
  usePrefsSync()
  const route = useRoute()
  const uploadTarget = useUploadTarget()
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
      <TransferPanel />
      <UploadDropZone target={uploadTarget} />
    </div>
  )
}

export default function App() {
  return (
    <AuthGate>
      <NodesProvider>
        <SearchProvider>
          <TransferProvider>
            <FileOpsProvider>
              <Shell />
            </FileOpsProvider>
          </TransferProvider>
        </SearchProvider>
      </NodesProvider>
    </AuthGate>
  )
}
