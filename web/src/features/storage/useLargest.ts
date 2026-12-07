import { useCallback, useEffect, useRef, useState } from 'react'
import { describeError } from '../../api/client'
import type { LargestFile } from '../../proto/generated'
import { appendUnique, fetchLargestPage } from './largest'

export interface LargestState {
  items: readonly LargestFile[]
  /** `loading` until the first page of this filter arrives. */
  status: 'loading' | 'ready' | 'error'
  error: string | null
  hasMore: boolean
  loadingMore: boolean
  /** The last "load more" failed (the rows already shown stay). */
  moreError: string | null
  loadMore: () => void
  /** Asks again from the first page (the error state's retry). */
  reload: () => void
}

interface Inner {
  key: string
  items: readonly LargestFile[]
  status: LargestState['status']
  error: string | null
  cursor: string | null
  moreError: string | null
  loadingMore: boolean
}

const EMPTY: Omit<Inner, 'key'> = { items: [], status: 'loading', error: null, cursor: null, moreError: null, loadingMore: false }

const isAbort = (e: unknown) => e instanceof DOMException && e.name === 'AbortError'

/**
 * The largest files for one machine filter (null: every machine). A new filter, or a change of
 * the hidden-files pref, drops the rows and starts over; a request for a filter that is no longer
 * wanted is aborted, so a slow answer can't replace a newer one.
 */
export function useLargest(node: string | null, hideHidden: boolean): LargestState {
  const [tick, setTick] = useState(0)
  const key = `${node ?? ''}|${hideHidden}|${tick}`
  const [answer, setState] = useState<Inner>({ key, ...EMPTY })
  // A new filter starts from nothing: the old rows belong to another question.
  const state = answer.key === key ? answer : { key, ...EMPTY }
  const abort = useRef<AbortController | null>(null)
  const busy = useRef(false)
  const cursorRef = useRef<string | null>(null)
  const filter = useRef({ node, hideHidden })

  useEffect(() => {
    const ac = new AbortController()
    abort.current = ac
    busy.current = false
    filter.current = { node, hideHidden }
    cursorRef.current = null
    fetchLargestPage({ node, hideHidden }, ac.signal).then(
      (res) => {
        if (ac.signal.aborted) return
        cursorRef.current = res.next_cursor ?? null
        setState({ key, items: appendUnique([], res.items), status: 'ready', error: null, cursor: res.next_cursor ?? null, moreError: null, loadingMore: false })
      },
      (e: unknown) => {
        if (ac.signal.aborted || isAbort(e)) return
        setState({ key, ...EMPTY, status: 'error', error: describeError(e) })
      },
    )
    return () => ac.abort()
  }, [node, hideHidden, key])

  const loadMore = useCallback(() => {
    const ac = abort.current
    const cursor = cursorRef.current
    if (!ac || ac.signal.aborted || !cursor || busy.current) return
    busy.current = true
    setState((s) => ({ ...s, loadingMore: true, moreError: null }))
    fetchLargestPage({ ...filter.current, cursor }, ac.signal).then(
      (res) => {
        busy.current = false
        if (ac.signal.aborted) return
        cursorRef.current = res.next_cursor ?? null
        setState((s) => ({ ...s, items: appendUnique(s.items, res.items), cursor: res.next_cursor ?? null, loadingMore: false }))
      },
      (e: unknown) => {
        busy.current = false
        if (ac.signal.aborted || isAbort(e)) return
        setState((s) => ({ ...s, loadingMore: false, moreError: describeError(e) }))
      },
    )
  }, [])

  const reload = useCallback(() => setTick((n) => n + 1), [])
  return {
    items: state.items,
    status: state.status,
    error: state.error,
    hasMore: state.cursor !== null,
    loadingMore: state.loadingMore,
    moreError: state.moreError,
    loadMore,
    reload,
  }
}
