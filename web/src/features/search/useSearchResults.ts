import { useEffect, useRef, useState } from 'react'
import { describeError } from '../../api/client'
import { usePrefs } from '../../app/prefs'
import type { SearchResponse } from '../../proto/generated'
import { searchFiles } from './api'
import { buildQuery, isSearchable, searchKey, type Filters } from './filters'

export const DEBOUNCE_MS = 130

interface State {
  key: string | null
  response: SearchResponse | null
  /** The search the error belongs to. */
  errorKey: string | null
  error: string | null
}

const EMPTY: State = { key: null, response: null, errorKey: null, error: null }

export interface SearchResults {
  /** Nothing to search for yet (no text, no filters). */
  idle: boolean
  /** An answer for the current search is still on its way; `response` may be an older one. */
  loading: boolean
  /** The last answer, kept (and shown dimmed) while the next one loads. */
  response: SearchResponse | null
  error: string | null
}

/**
 * Searches as the text and filters change: typing is debounced, filter changes go out
 * at once, a newer search cancels the older request, and an answer to an older search
 * is dropped even if it arrives last.
 */
export function useSearchResults(text: string, filters: Filters): SearchResults {
  const [state, setState] = useState<State>(EMPTY)
  const previousText = useRef(text)

  // The "Show hidden files" preference is part of the search: flipping it searches again.
  const showHidden = usePrefs().show_hidden
  const idle = !isSearchable(buildQuery(text, filters, 0, showHidden))
  const key = idle ? null : searchKey(text, filters, showHidden)

  // Going back to nothing forgets the old results, so the next search doesn't start on stale rows.
  if (idle && (state.response || state.errorKey !== null)) setState(EMPTY)

  useEffect(() => {
    const typed = previousText.current !== text
    previousText.current = text
    if (key === null) return
    const ac = new AbortController()
    const timer = window.setTimeout(
      () => {
        searchFiles(buildQuery(text, filters, Date.now(), showHidden), ac.signal).then(
          (response) => {
            // The cleanup below aborts the controller when a newer search starts, which also
            // covers a mocked or buggy transport that ignores the signal.
            if (ac.signal.aborted) return
            setState({ key, response, errorKey: null, error: null })
          },
          (e: unknown) => {
            if (ac.signal.aborted || (e instanceof DOMException && e.name === 'AbortError')) return
            setState((s) => ({ ...s, errorKey: key, error: describeError(e) }))
          },
        )
      },
      typed ? DEBOUNCE_MS : 0,
    )
    return () => {
      window.clearTimeout(timer)
      ac.abort()
    }
    // `key` carries `text`, `filters` and `showHidden`: it changes exactly when any does.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key])

  const failed = key !== null && state.errorKey === key
  return {
    idle,
    loading: key !== null && state.key !== key && !failed,
    response: idle ? null : state.response,
    error: failed ? state.error : null,
  }
}
