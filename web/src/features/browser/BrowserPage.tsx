import { CloudOff, FileQuestion, ServerCrash, ShieldAlert } from 'lucide-react'
import { isApiError, describeError } from '../../api/client'
import { browseHref, rawHref } from '../../api/urls'
import { formatRelative } from '../../app/format'
import { baseName, parentPath } from '../../app/paths'
import { Button } from '../../ui/Button'
import { EmptyState } from '../../ui/EmptyState'
import { Link } from '../../ui/Link'
import { Spinner } from '../../ui/Spinner'
import { useDocumentTitle, useNow } from '../../ui/hooks'
import { useNodes } from '../nodes/nodes'
import type { NodeSummary } from '../../proto/generated'
import { Breadcrumb } from './Breadcrumb'
import { FolderView } from './FolderView'
import { useListing } from './useListing'
import './browser.css'

/** The node is offline and this folder was never indexed: there is nothing cached to show. */
function NotInIndex({ node, path, lastSeen, revoked, onRetry }: { node: string; path: string; lastSeen: string; revoked: boolean; onRetry: () => void }) {
  return (
    <EmptyState icon={CloudOff} title={`${node} is offline`} testId="not-in-index">
      <p>
        {node} is offline (last seen {lastSeen}), and {path === '/' ? 'nothing from it is in the index yet' : "this folder isn't in the index"}.
        There is no cached listing to show.
      </p>
      {revoked && <p>Its credential was revoked. Re-enroll it from Admin to bring it back.</p>}
      <div className="empty-actions">
        <Button onClick={onRetry}>Try again</Button>
        {path !== '/' && <Link href={browseHref(node, parentPath(path))}>Go up a level</Link>}
      </div>
    </EmptyState>
  )
}

function FolderContents({ node, path, summary }: { node: string; path: string; summary: NodeSummary }) {
  const now = useNow()
  const listing = useListing(node, path, summary.online)
  const lastSeen = formatRelative(summary.last_seen_ms, now)

  if (listing.status === 'loading') {
    return (
      <div className="pane-center">
        <Spinner label="Loading folder" />
      </div>
    )
  }
  if (listing.status === 'error') {
    const { error } = listing
    if (error.code === 'node_offline' && !summary.online) {
      return <NotInIndex node={node} path={path} lastSeen={lastSeen} revoked={summary.revoked} onRetry={listing.reload} />
    }
    if (error.code === 'not_a_directory') {
      return (
        <EmptyState icon={FileQuestion} title={`${baseName(path)} is a file`} testId="folder-error">
          <p>This link points at a file, not a folder.</p>
          <a className="btn btn-primary btn-md" href={rawHref(node, path, { download: true })} download={baseName(path)}>
            Download it
          </a>
          <Link href={browseHref(node, parentPath(path))}>Open the folder it is in</Link>
        </EmptyState>
      )
    }
    const Icon = error.code === 'permission_denied' ? ShieldAlert : ServerCrash
    return (
      <EmptyState icon={Icon} title="Can't open this folder" tone="error" testId="folder-error">
        <p>{describeError(error)}</p>
        <p className="muted" data-testid="folder-error-code">
          {isApiError(error) ? error.code : ''}
        </p>
        <div className="empty-actions">
          <Button variant="primary" onClick={listing.reload}>
            Try again
          </Button>
          {path !== '/' && <Link href={browseHref(node, parentPath(path))}>Go up a level</Link>}
        </div>
      </EmptyState>
    )
  }

  // A cached listing (or a live one the node's just lost) can't serve files: everything that
  // needs the node is disabled, each with its reason. Folder navigation keeps working.
  const cached = listing.data.cached || !summary.online
  return (
    <FolderView
      node={node}
      path={path}
      summary={summary}
      entries={listing.data.entries}
      disabled={cached}
      cached={cached}
      onReload={listing.reload}
      banner={
        cached && (
          <div className="banner" role="status" data-testid="offline-banner">
            <CloudOff size={15} aria-hidden="true" />
            {summary.online ? (
              <span>{node} is back online. Updating the listing…</span>
            ) : (
              <span>
                {node} is offline (last seen {lastSeen}). Showing the cached index; it may be out of date. Downloads and
                drag-out need the node online.
              </span>
            )}
          </div>
        )
      }
    />
  )
}

export function BrowserPage({ node, path }: { node: string; path: string }) {
  const { nodes, status } = useNodes()
  const summary = nodes.find((n) => n.name === node)
  useDocumentTitle(path === '/' ? node : `${baseName(path)} — ${node}`)

  let body
  if (!summary) {
    body =
      status === 'loading' ? (
        <div className="pane-center">
          <Spinner label="Loading nodes" />
        </div>
      ) : (
        <EmptyState icon={FileQuestion} title={`No node named “${node}”`} testId="node-missing">
          <p>It may have been renamed or removed.</p>
          <Link href="/">Back to all nodes</Link>
        </EmptyState>
      )
  } else {
    body = <FolderContents key={`${node}\n${path}`} node={node} path={path} summary={summary} />
  }

  return (
    <section className={`browser${summary && !summary.online ? ' is-offline' : ''}`} aria-label={`Files on ${node}`}>
      <header className="browser-head">
        <Breadcrumb node={node} path={path} />
      </header>
      {body}
    </section>
  )
}
