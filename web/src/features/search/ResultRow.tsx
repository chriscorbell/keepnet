import { Download, WifiOff } from 'lucide-react'
import { Fragment } from 'react'
import { formatRelative, formatSize } from '../../app/format'
import { parentPath } from '../../app/paths'
import type { SearchHit } from '../../proto/generated'
import { CategoryIcon } from '../browser/icons'
import './search-rows.css'

/** Splits `text` around case-insensitive occurrences of any of `terms`. */
export function highlightParts(text: string, terms: readonly string[]): { text: string; match: boolean }[] {
  const useful = terms.filter(Boolean).sort((a, b) => b.length - a.length)
  if (useful.length === 0) return [{ text, match: false }]
  const re = new RegExp(`(${useful.map((t) => t.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')).join('|')})`, 'gi')
  return text
    .split(re)
    .map((part, i) => ({ text: part, match: i % 2 === 1 }))
    .filter((p) => p.text !== '')
}

export function queryTerms(q: string): string[] {
  return q.split(/\s+/).filter(Boolean)
}

export function Highlight({ text, terms }: { text: string; terms: readonly string[] }) {
  return (
    <>
      {highlightParts(text, terms).map((p, i) => (
        <Fragment key={i}>{p.match ? <mark className="search-mark">{p.text}</mark> : p.text}</Fragment>
      ))}
    </>
  )
}

interface Props {
  id: string
  hit: SearchHit
  terms: readonly string[]
  active: boolean
  now: number
  onOpen: () => void
  onDownload: () => void
  onHover: () => void
}

export function ResultRow({ id, hit, terms, active, now, onOpen, onDownload, onHover }: Props) {
  const { entry, node, online } = hit
  const isFile = entry.kind === 'file'
  const where = parentPath(entry.path)
  return (
    <li
      id={id}
      role="option"
      aria-selected={active}
      className={`search-row${active ? ' is-active' : ''}${online ? '' : ' is-offline'}`}
      data-testid="search-result"
      data-node={node}
      data-path={entry.path}
      data-online={online ? 'true' : 'false'}
      onClick={onOpen}
      // Scrolling under a still pointer fires mousemove with no movement; only a real move selects.
      onMouseMove={(e) => (e.movementX !== 0 || e.movementY !== 0) && onHover()}
    >
      <CategoryIcon category={entry.category} size={18} />
      <div className="search-main">
        <span className="search-name">
          <Highlight text={entry.name} terms={terms} />
        </span>
        <span className="search-path" title={`${node}:${entry.path}`}>
          <Highlight text={where} terms={terms} />
        </span>
      </div>
      <div className="search-meta">
        <span className="search-node">{node}</span>
        {!online && (
          <span className="search-badge" title="This node is offline. Results come from its last index." data-testid="offline-badge">
            <WifiOff size={11} aria-hidden="true" />
            offline
          </span>
        )}
        <span className="search-size">{isFile ? formatSize(entry.size) : ''}</span>
        <span className="search-when">{entry.mtime_ms === undefined ? '—' : formatRelative(entry.mtime_ms, now)}</span>
      </div>
      {isFile ? (
        <button
          type="button"
          tabIndex={-1}
          className="icon-btn search-dl"
          aria-label={online ? `Download ${entry.name}` : `Download ${entry.name} (node offline)`}
          aria-disabled={online ? undefined : true}
          title={online ? 'Download' : `${node} is offline. Downloads need the node online.`}
          data-testid="search-download"
          onClick={(e) => {
            e.stopPropagation()
            onDownload()
          }}
        >
          <Download size={16} aria-hidden="true" />
        </button>
      ) : (
        <span className="search-dl-spacer" aria-hidden="true" />
      )}
    </li>
  )
}
