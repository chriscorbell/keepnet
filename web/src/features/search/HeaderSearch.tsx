import { Search, SearchX, TriangleAlert, X } from 'lucide-react'
import { useEffect, useId, useRef, useState, type KeyboardEvent } from 'react'
import { rawHref } from '../../api/urls'
import { navigate } from '../../app/location'
import type { SearchHit, SearchResponse } from '../../proto/generated'
import { useNow } from '../../ui/hooks'
import { triggerDownload } from '../browser/download'
import { NO_FILTERS } from './filters'
import { registerHeaderField } from './headerField'
import { hitHref, hitKey } from './hitHref'
import { queryTerms, ResultRow } from './ResultRow'
import { shortcutLabel, useSearchPalette } from './SearchProvider'
import { useSearchResults } from './useSearchResults'
import './header-search.css'

/** Rows the dropdown shows; the palette has the rest. */
export const DROPDOWN_ROWS = 8
/** A first search that takes longer than this shows "Searching…" (a quick one never flashes it). */
const SPINNER_DELAY_MS = 250

interface Cursor {
  /** The response the highlight belongs to: a new answer starts with nothing highlighted. */
  of: SearchResponse | null
  index: number
}

/** True once `on` has held for `ms`; false the moment it stops. */
function useDelayed(on: boolean, ms: number): boolean {
  const [since, setSince] = useState<number | null>(null)
  useEffect(() => {
    if (!on) return
    const timer = window.setTimeout(() => setSince(Date.now()), ms)
    return () => {
      window.clearTimeout(timer)
      setSince(null)
    }
  }, [on, ms])
  return on && since !== null
}

/**
 * The always-visible search field in the desktop header, with live results in a dropdown. It shares
 * the palette's backend, filters and ranking. Enter on a highlighted result opens it; Enter on
 * plain text hands the text to the full palette (with its filters).
 */
export function HeaderSearch() {
  const palette = useSearchPalette()
  const now = useNow(60_000)
  const uid = useId()
  const listId = `${uid}-results`
  const optionId = (i: number) => `${uid}-opt-${i}`
  const root = useRef<HTMLDivElement>(null)
  const input = useRef<HTMLInputElement>(null)

  const [text, setText] = useState('')
  const [focused, setFocused] = useState(false)
  // Escape (or a click outside) hides the dropdown until the next keystroke or click in the field.
  const [dismissed, setDismissed] = useState(false)
  const hasText = text.trim() !== ''
  const expanded = focused && hasText && !dismissed

  // Searches only once there is something to show: an unfocused or dismissed field stays quiet.
  const results = useSearchResults(expanded ? text : '', NO_FILTERS)
  const { response } = results
  const showError = results.error !== null
  const hits = response?.hits.slice(0, DROPDOWN_ROWS) ?? []
  // Old rows may stay on screen, dimmed, while the next search runs; the keyboard never acts on them.
  const settled = !results.loading && !showError
  const actionable = settled ? hits : []

  const [cursor, setCursor] = useState<Cursor>({ of: null, index: -1 })
  const active = cursor.of === response && cursor.index < actionable.length ? cursor.index : -1
  const moveTo = (index: number) => setCursor({ of: response, index })

  useEffect(() => registerHeaderField(input.current, () => setDismissed(false)), [])

  // A click outside closes the dropdown (the field loses focus by itself; this covers a click on
  // something that doesn't take focus, while the field keeps it).
  useEffect(() => {
    if (!expanded) return
    const onDown = (e: PointerEvent) => {
      if (root.current && !root.current.contains(e.target as Node)) setDismissed(true)
    }
    document.addEventListener('pointerdown', onDown, true)
    return () => document.removeEventListener('pointerdown', onDown, true)
  }, [expanded])

  useEffect(() => {
    if (active >= 0) document.getElementById(optionId(active))?.scrollIntoView?.({ block: 'nearest' })
    // optionId only depends on uid
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [active, response])

  const finish = () => {
    setText('')
    setDismissed(false)
    input.current?.blur()
  }
  const openHit = (hit: SearchHit) => {
    finish()
    navigate(hitHref(hit))
  }
  const downloadHit = (hit: SearchHit) => {
    if (hit.entry.kind !== 'file' || !hit.online) return
    triggerDownload(rawHref(hit.node, hit.entry.path, { download: true }), hit.entry.name)
    finish()
  }
  const openPalette = () => {
    const typed = text.trim()
    // The field keeps focus, so closing the palette puts the keyboard back here.
    setText('')
    setDismissed(false)
    palette.open(typed)
  }

  const onKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    // keyCode 229: Safari sends the IME's own keys with isComposing false.
    if (e.nativeEvent.isComposing || e.keyCode === 229) return
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      if (!hasText) return
      e.preventDefault()
      if (dismissed) {
        setDismissed(false)
        return
      }
      if (actionable.length === 0) return
      const step = e.key === 'ArrowDown' ? 1 : -1
      moveTo(active < 0 ? (step === 1 ? 0 : actionable.length - 1) : (active + step + actionable.length) % actionable.length)
    } else if (e.key === 'Enter') {
      e.preventDefault()
      const hit = actionable[active]
      if (hit) {
        if (e.metaKey || e.ctrlKey || e.shiftKey) downloadHit(hit)
        else openHit(hit)
      } else if (hasText) {
        openPalette()
      }
    } else if (e.key === 'Escape') {
      if (expanded) {
        e.stopPropagation()
        setDismissed(true)
      } else {
        input.current?.blur()
      }
    }
  }

  const terms = queryTerms(response?.q ?? '')
  const firstLoad = response === null && !showError && results.loading
  const slowFirstLoad = useDelayed(firstLoad, SPINNER_DELAY_MS)
  const noResults = !showError && !results.loading && response !== null && response.hits.length === 0
  const more = response ? response.hits.length > hits.length || response.truncated : false
  const shown = !showError && hits.length > 0

  const status = showError
    ? ''
    : results.loading
      ? 'Searching'
      : noResults
        ? 'No results'
        : response
          ? `${hits.length}${more ? ' or more' : ''} ${hits.length === 1 ? 'result' : 'results'}`
          : ''

  return (
    <div ref={root} className="header-search" data-testid="header-search" data-open={expanded}>
      <div className="header-search-field">
        <Search size={18} aria-hidden="true" className="header-search-icon" />
        <input
          ref={input}
          type="text"
          role="combobox"
          className="header-search-input"
          aria-label="Search files"
          aria-keyshortcuts="Control+K Meta+K"
          aria-haspopup="listbox"
          aria-autocomplete="list"
          aria-expanded={expanded}
          aria-controls={expanded ? listId : undefined}
          aria-activedescendant={expanded && active >= 0 ? optionId(active) : undefined}
          autoComplete="off"
          autoCorrect="off"
          autoCapitalize="off"
          spellCheck={false}
          enterKeyHint="search"
          placeholder="Search files"
          value={text}
          maxLength={256}
          onChange={(e) => {
            setText(e.target.value)
            setDismissed(false)
          }}
          onFocus={() => {
            setFocused(true)
            setDismissed(false)
          }}
          onBlur={() => setFocused(false)}
          onClick={() => setDismissed(false)}
          onKeyDown={onKeyDown}
          data-testid="header-search-input"
        />
        {results.loading && expanded && <span className="search-spin header-search-spin" aria-hidden="true" />}
        {hasText ? (
          <button
            type="button"
            className="icon-btn header-search-clear"
            aria-label="Clear search"
            tabIndex={-1}
            // Keep focus in the field: the clear button must not close the dropdown by blurring it.
            onMouseDown={(e) => e.preventDefault()}
            onClick={() => {
              setText('')
              input.current?.focus()
            }}
            data-testid="header-search-clear"
          >
            <X size={16} aria-hidden="true" />
          </button>
        ) : (
          !focused && (
            <kbd className="header-search-kbd" aria-hidden="true">
              {shortcutLabel()}
            </kbd>
          )
        )}
      </div>

      <span className="visually-hidden" role="status" data-testid="header-search-status">
        {expanded ? status : ''}
      </span>

      {expanded && (
        // A mouse press anywhere in the dropdown must not blur the field, or the click would land on nothing.
        <div className="header-search-pop" onMouseDown={(e) => e.preventDefault()} data-testid="header-search-pop">
          {showError && (
            <p className="header-search-state is-error" role="alert" data-testid="header-search-error">
              <TriangleAlert size={16} aria-hidden="true" />
              {results.error}
            </p>
          )}
          {slowFirstLoad && (
            <p className="header-search-state" data-testid="header-search-loading">
              <span className="search-spin" aria-hidden="true" /> Searching…
            </p>
          )}
          {noResults && (
            <p className="header-search-state" data-testid="header-search-empty">
              <SearchX size={16} aria-hidden="true" />
              No results
            </p>
          )}
          <ul
            id={listId}
            role="listbox"
            aria-label="Results"
            aria-busy={results.loading}
            className={`search-list header-search-list${results.loading ? ' is-loading' : ''}`}
            hidden={!shown}
            data-testid="header-search-results"
          >
            {shown &&
              hits.map((hit, i) => (
                <ResultRow
                  key={hitKey(hit)}
                  id={optionId(i)}
                  hit={hit}
                  terms={terms}
                  active={i === active}
                  now={now}
                  onOpen={() => openHit(hit)}
                  onDownload={() => downloadHit(hit)}
                  onHover={() => undefined}
                />
              ))}
          </ul>
          {(shown || noResults || showError) && (
            <button type="button" className="header-search-all" tabIndex={-1} onClick={openPalette} data-testid="header-search-all">
              <Search size={14} aria-hidden="true" />
              <span>{more ? 'See all results and filter' : 'Filter and see all results'}</span>
              <kbd>↵</kbd>
            </button>
          )}
        </div>
      )}
    </div>
  )
}
