import { Menu as MenuIcon, SearchX } from 'lucide-react'
import { lazy, Suspense, useState, type ReactNode } from 'react'
import { useLocationKey, useRoute } from './app/location'
import { usePrefsSync } from './app/prefs'
import { AuthGate } from './features/auth/session'
import { BrowserPage } from './features/browser/BrowserPage'
import { HomePage } from './features/home/HomePage'
import { FileOpsProvider } from './features/fileops/FileOpsProvider'
import { writeBlockReason } from './features/fileops/permissions'
import { NodesProvider, useNodes } from './features/nodes/nodes'
import { Sidebar } from './features/nodes/Sidebar'
import { HeaderSearch } from './features/search/HeaderSearch'
import { SearchIconButton, SearchProvider } from './features/search/SearchProvider'
import { ShortcutsHelp } from './features/shortcuts/ShortcutsHelp'
import { TransferPanel } from './features/transfers/TransferPanel'
import { TransferProvider } from './features/transfers/TransferProvider'
import { UploadDropZone, type UploadTarget } from './features/upload/UploadDropZone'
import { EmptyState } from './ui/EmptyState'
import { Link } from './ui/Link'
import { Spinner } from './ui/Spinner'
import { useDocumentTitle, usePhone } from './ui/hooks'
import './styles/app.css'

const AdminPage = lazy(() => import('./features/admin/AdminPage'))
const StarredPage = lazy(() => import('./features/library/StarredPage'))
const StoragePage = lazy(() => import('./features/storage/StoragePage'))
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

function Routes() {
  const route = useRoute()
  let page: ReactNode
  switch (route.name) {
    case 'home':
      page = <HomePage />
      break
    case 'browse':
      page = <BrowserPage node={route.node} path={route.path} />
      break
    case 'admin':
      page = <AdminPage />
      break
    case 'starred':
      page = <StarredPage />
      break
    case 'storage':
      page = <StoragePage />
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
  // Phones keep the bar with the menu and search buttons; the header with the search field is for bigger screens.
  const phone = usePhone()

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
      <div className="content">
        {!phone && (
          <header className="topbar" data-testid="topbar">
            <HeaderSearch />
          </header>
        )}
        <main className="main" id="main">
          <Routes />
        </main>
      </div>
      <TransferPanel />
      <UploadDropZone target={uploadTarget} />
      <ShortcutsHelp />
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
