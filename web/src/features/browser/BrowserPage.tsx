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

export function OfflinePanel({ node, lastSeen }: { node: NodeSummary; lastSeen: string }) {
  return (
    <EmptyState icon={CloudOff} title={`${node.name} is offline`} testId="offline-panel">
      <p>
        {node.name} is offline (last seen {lastSeen}). Browsing needs the node online for now.
      </p>
      {node.revoked && <p>Its credential was revoked. Re-enroll it from Admin to bring it back.</p>}
    </EmptyState>
  )
}

function FolderContents({ node, path, summary }: { node: string; path: string; summary: NodeSummary }) {
  const now = useNow()
  const listing = useListing(node, path, summary.online)
  const lastSeen = formatRelative(summary.last_seen_ms, now)

  if (listing.status === 'idle') return <OfflinePanel node={summary} lastSeen={lastSeen} />
  if (listing.status === 'loading') {
    return (
      <div className="pane-center">
        <Spinner label="Loading folder" />
      </div>
    )
  }
  if (listing.status === 'error') {
    const { error } = listing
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
  return (
    <FolderView
      node={node}
      path={path}
      entries={listing.data.entries}
      disabled={!summary.online}
      onReload={listing.reload}
      banner={
        !summary.online && (
          <div className="banner" role="status" data-testid="offline-banner">
            <CloudOff size={15} aria-hidden="true" />
            {node} is offline (last seen {lastSeen}). Downloads are disabled until it is back.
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
    <section className="browser" aria-label={`Files on ${node}`}>
      <header className="browser-head">
        <Breadcrumb node={node} path={path} />
      </header>
      {body}
    </section>
  )
}
