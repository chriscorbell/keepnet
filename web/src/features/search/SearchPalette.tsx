import { Search, SearchX, TriangleAlert } from 'lucide-react'
import { useEffect, useId, useRef, useState, type KeyboardEvent } from 'react'
import { createPortal } from 'react-dom'
import { browseHref, rawHref } from '../../api/urls'
import { navigate } from '../../app/location'
import { parentPath } from '../../app/paths'
import type { SearchHit, SearchResponse } from '../../proto/generated'
import { useNow } from '../../ui/hooks'
import { triggerDownload } from '../browser/download'
import { useNodes } from '../nodes/nodes'
import { FilterBar } from './FilterBar'
import { NO_FILTERS, type Filters } from './filters'
import { queryTerms, ResultRow } from './ResultRow'
import { useSearchResults } from './useSearchResults'
import './search.css'

const TABBABLE = 'input, button:not([disabled]):not([tabindex="-1"])'

/** Where Enter goes: a folder opens itself, a file opens the folder that holds it. */
export function hitHref(hit: SearchHit): string {
  return browseHref(hit.node, hit.entry.kind === 'dir' ? hit.entry.path : parentPath(hit.entry.path))
}

const hitKey = (hit: SearchHit) => `${hit.node}\u0000${hit.entry.path}`

interface Cursor {
  /** The response the index belongs to: a new answer starts at the top again. */
  of: SearchResponse | null
  index: number
}

export default function SearchPalette({ onClose }: { onClose: () => void }) {
  const { nodes } = useNodes()
  const now = useNow(60_000)
  const [text, setText] = useState('')
  const [filters, setFilters] = useState<Filters>(NO_FILTERS)
  const results = useSearchResults(text, filters)
  const { response } = results
  const hits = response?.hits ?? []

  const [cursor, setCursor] = useState<Cursor>({ of: null, index: 0 })
  const active = hits.length === 0 ? -1 : cursor.of === response ? Math.min(cursor.index, hits.length - 1) : 0
  const moveTo = (index: number) => setCursor({ of: response, index })

  const uid = useId()
  const listId = `${uid}-results`
  const optionId = (i: number) => `${uid}-opt-${i}`
  const root = useRef<HTMLDivElement>(null)
  const input = useRef<HTMLInputElement>(null)
  const restoreFocus = useRef(true)

  // Focus the box on open and give focus back when the palette closes (unless a result moved the user).
  useEffect(() => {
    const previous = document.activeElement as HTMLElement | null
    input.current?.focus()
    return () => {
      if (restoreFocus.current) previous?.focus?.()
    }
  }, [])

  // Another Ctrl+K while open just selects the box again.
  useEffect(() => {
    const onKey = (e: globalThis.KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && !e.altKey && !e.shiftKey && e.key.toLowerCase() === 'k') {
        input.current?.focus()
        input.current?.select()
      }
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [])

  useEffect(() => {
    if (active >= 0) document.getElementById(optionId(active))?.scrollIntoView?.({ block: 'nearest' })
    // optionId only depends on uid
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [active, response])

  const open = (hit: SearchHit) => {
    restoreFocus.current = false
    onClose()
    navigate(hitHref(hit))
  }
  const download = (hit: SearchHit) => {
    if (hit.entry.kind !== 'file' || !hit.online) return
    triggerDownload(rawHref(hit.node, hit.entry.path, { download: true }), hit.entry.name)
    onClose()
  }

  const onInputKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.nativeEvent.isComposing) return
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      if (hits.length === 0) return
      e.preventDefault()
      const step = e.key === 'ArrowDown' ? 1 : -1
      moveTo((active + step + hits.length) % hits.length)
    } else if (e.key === 'Enter') {
      const hit = hits[active]
      if (!hit) return
      e.preventDefault()
      if (e.metaKey || e.ctrlKey || e.shiftKey) download(hit)
      else open(hit)
    }
  }

  const onKeyDown = (e: KeyboardEvent) => {
    if (e.key === 'Escape') {
      e.stopPropagation()
      onClose()
      return
    }
    if (e.key !== 'Tab' || !root.current) return
    const items = [...root.current.querySelectorAll<HTMLElement>(TABBABLE)]
    const first = items[0]
    const last = items[items.length - 1]
    if (!first || !last) return
    if (e.shiftKey && document.activeElement === first) {
      e.preventDefault()
      last.focus()
    } else if (!e.shiftKey && document.activeElement === last) {
      e.preventDefault()
      first.focus()
    }
  }

  const terms = queryTerms(response?.q ?? '')
  const showError = results.error !== null
  const noResults = !showError && !results.idle && !results.loading && response !== null && hits.length === 0
  const firstLoad = !results.idle && response === null && !showError
  const activeHit = hits[active]

  return createPortal(
    <div className="search-backdrop" onMouseDown={(e) => e.target === e.currentTarget && onClose()}>
      <div ref={root} className="search-dialog" role="dialog" aria-modal="true" aria-label="Search" onKeyDown={onKeyDown} data-testid="search-dialog">
        <div className="search-box">
          <Search size={18} aria-hidden="true" className="search-box-icon" />
          <input
            ref={input}
            type="text"
            role="combobox"
            aria-label="Search files and folders"
            aria-expanded={hits.length > 0}
            aria-controls={listId}
            aria-autocomplete="list"
            aria-activedescendant={active >= 0 ? optionId(active) : undefined}
            autoComplete="off"
            autoCorrect="off"
            autoCapitalize="off"
            spellCheck={false}
            enterKeyHint="go"
            placeholder="Search every node…"
            value={text}
            maxLength={256}
            onChange={(e) => setText(e.target.value)}
            onKeyDown={onInputKeyDown}
            data-testid="search-input"
          />
          {results.loading && (
            <span className="search-spin" aria-hidden="true" />
          )}
        </div>

        <FilterBar filters={filters} onChange={setFilters} nodes={nodes} />

        <div className="search-body">
          {response?.note && !showError && (
            <p className="search-note" data-testid="search-note">
              {response.note}
            </p>
          )}
          {showError && (
            <p className="search-state is-error" role="alert" data-testid="search-error">
              <TriangleAlert size={18} aria-hidden="true" />
              {results.error}
            </p>
          )}
          {results.idle && (
            <p className="search-state" data-testid="search-hint">
              Type to search names and folders on every node, including offline ones. One- and two-letter words only match the start of a name.
            </p>
          )}
          {firstLoad && (
            <p className="search-state">
              <span className="search-spin" aria-hidden="true" /> Searching…
            </p>
          )}
          {noResults && (
            <p className="search-state" data-testid="search-empty">
              <SearchX size={18} aria-hidden="true" />
              {response.q ? `No results for “${response.q}”.` : 'Nothing matches those filters.'}
            </p>
          )}
          <ul
            id={listId}
            role="listbox"
            aria-label="Results"
            aria-busy={results.loading}
            className={`search-list${results.loading ? ' is-loading' : ''}`}
            hidden={hits.length === 0 || showError}
            data-testid="search-results"
          >
            {!showError &&
              hits.map((hit, i) => (
                <ResultRow
                  key={hitKey(hit)}
                  id={optionId(i)}
                  hit={hit}
                  terms={terms}
                  active={i === active}
                  now={now}
                  onOpen={() => open(hit)}
                  onDownload={() => download(hit)}
                  onHover={() => i !== active && moveTo(i)}
                />
              ))}
          </ul>
        </div>

        <div className="search-foot">
          <span className="search-count" role="status" data-testid="search-status">
            {results.loading
              ? 'Searching…'
              : response && !showError && !results.idle
                ? `${hits.length}${response.truncated ? '+' : ''} ${hits.length === 1 ? 'result' : 'results'}${response.truncated ? ' (refine to narrow down)' : ''}`
                : ''}
          </span>
          <span className="search-keys" aria-hidden="true">
            <span>
              <kbd>↑</kbd>
              <kbd>↓</kbd> move
            </span>
            <span>
              <kbd>↵</kbd> open folder
            </span>
            {activeHit?.entry.kind === 'file' && activeHit.online && (
              <span>
                <kbd>⌘/Ctrl ↵</kbd> download
              </span>
            )}
            <span>
              <kbd>esc</kbd> close
            </span>
          </span>
        </div>
      </div>
    </div>,
    document.body,
  )
}
