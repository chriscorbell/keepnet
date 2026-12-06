import { Clock } from 'lucide-react'
import { describeError } from '../../api/client'
import { openFileHref } from '../../api/urls'
import { formatDate, formatRelative } from '../../app/format'
import { parentPath } from '../../app/paths'
import type { RecentAction } from '../../proto/generated'
import { Button } from '../../ui/Button'
import { EmptyState } from '../../ui/EmptyState'
import { useDocumentTitle, useNow } from '../../ui/hooks'
import { Link } from '../../ui/Link'
import { Spinner } from '../../ui/Spinner'
import { CategoryIcon } from '../browser/icons'
import { useNotices } from '../fileops/FileOpsProvider'
import { useRecent } from './recent'
import './library.css'

const ACTION: Record<RecentAction, string> = { opened: 'Opened', previewed: 'Previewed', downloaded: 'Downloaded' }

export default function RecentPage() {
  useDocumentTitle('Recent — Keepnet')
  const now = useNow()
  const notices = useNotices()
  const { items, status, error, clear } = useRecent()

  let body
  if (status === 'loading' && items.length === 0) {
    body = (
      <div className="pane-center">
        <Spinner label="Loading recent files" />
      </div>
    )
  } else if (status === 'error' && items.length === 0) {
    body = (
      <EmptyState icon={Clock} title="Can't load recent files" tone="error" testId="recent-error">
        <p>{error}</p>
      </EmptyState>
    )
  } else if (items.length === 0) {
    body = (
      <EmptyState icon={Clock} title="No recent files" testId="recent-empty">
        <p>Files you preview or download show up here.</p>
      </EmptyState>
    )
  } else {
    body = (
      <ul className="lib-list" data-testid="recent-list">
        {items.map((r) => {
          const dir = parentPath(r.path)
          return (
            <li key={`${r.node}\n${r.path}`} className="lib-row">
              <span className="lib-main">
                <CategoryIcon category={r.category} size={18} />
                <Link href={openFileHref(r.node, r.path)} title={`${r.node}:${r.path}`}>
                  {r.name}
                </Link>
                <span className="lib-sub">
                  {r.node}:{dir}
                </span>
              </span>
              <span className="lib-meta" title={formatDate(r.at_ms)}>
                {ACTION[r.action]} {formatRelative(r.at_ms, now)}
              </span>
            </li>
          )
        })}
      </ul>
    )
  }

  return (
    <div className="page" data-testid="recent-page">
      <div className="lib-head">
        <h1>
          <Clock size={22} aria-hidden="true" />
          Recent
        </h1>
        {items.length > 0 && (
          <Button
            onClick={() =>
              void clear().catch((e: unknown) => notices.error(`Couldn't clear the list. ${describeError(e)}`))
            }
          >
            Clear
          </Button>
        )}
      </div>
      {body}
    </div>
  )
}
