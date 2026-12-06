import { Pin as PinIcon, X } from 'lucide-react'
import { browseHref } from '../../api/urls'
import { EmptyState } from '../../ui/EmptyState'
import { useDocumentTitle } from '../../ui/hooks'
import { Link } from '../../ui/Link'
import { Spinner } from '../../ui/Spinner'
import { CategoryIcon } from '../browser/icons'
import { usePins } from './pins'
import './library.css'

export default function PinnedPage() {
  useDocumentTitle('Pinned — Keepnet')
  const { pins, status, unpin } = usePins()

  let body
  if (status === 'loading' && pins.length === 0) {
    body = (
      <div className="pane-center">
        <Spinner label="Loading pinned folders" />
      </div>
    )
  } else if (status === 'error' && pins.length === 0) {
    body = (
      <EmptyState icon={PinIcon} title="Can't load pinned folders" tone="error" testId="pinned-error">
        <p>The hub didn't answer. Reload the page to try again.</p>
      </EmptyState>
    )
  } else if (pins.length === 0) {
    body = (
      <EmptyState icon={PinIcon} title="No pinned folders yet" testId="pinned-empty">
        <p>Pin a folder from its toolbar to keep it one click away in the sidebar.</p>
      </EmptyState>
    )
  } else {
    body = (
      <ul className="lib-list" data-testid="pinned-list">
        {pins.map((p) => (
          <li key={p.id} className="lib-row">
            <span className="lib-main">
              <CategoryIcon category="folder" size={18} />
              <Link href={browseHref(p.node, p.path)}>{p.name}</Link>
              <span className="lib-sub">
                {p.node}:{p.path}
              </span>
            </span>
            <button type="button" className="icon-btn" aria-label={`Unpin ${p.name}`} title="Unpin" onClick={() => void unpin(p.id)}>
              <X size={16} aria-hidden="true" />
            </button>
          </li>
        ))}
      </ul>
    )
  }

  return (
    <div className="page" data-testid="pinned-page">
      <div className="lib-head">
        <h1>
          <PinIcon size={22} aria-hidden="true" />
          Pinned
        </h1>
      </div>
      {body}
    </div>
  )
}
