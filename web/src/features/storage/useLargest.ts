import { useCallback, useEffect, useRef, useState } from 'react'
import { describeError } from '../../api/client'
import type { LargestFile } from '../../proto/generated'
import { appendUnique, fetchLargestPage, rowKey } from './largest'

export interface LargestState {
  items: readonly LargestFile[]
  /** `loading` until the first page of this filter arrives. */
  status: 'loading' | 'ready' | 'error'
  error: string | null
  hasMore: boolean
  loadingMore: boolean
  /** The last "load more" failed (the rows already shown stay). */
  moreError: string | null
  /** Loads the next page. Resolves to the rows it added (none when there was no page to load), or null when it failed. */
  loadMore: () => Promise<readonly LargestFile[] | null>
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
  const busy = useRef<Promise<readonly LargestFile[] | null> | null>(null)
  const shown = useRef<readonly LargestFile[]>([])
  const cursorRef = useRef<string | null>(null)
  const filter = useRef({ node, hideHidden })

  useEffect(() => {
    const ac = new AbortController()
    abort.current = ac
    busy.current = null
    shown.current = []
    filter.current = { node, hideHidden }
    cursorRef.current = null
    fetchLargestPage({ node, hideHidden }, ac.signal).then(
      (res) => {
        if (ac.signal.aborted) return
        cursorRef.current = res.next_cursor ?? null
        shown.current = appendUnique([], res.items)
        setState({ key, items: shown.current, status: 'ready', error: null, cursor: res.next_cursor ?? null, moreError: null, loadingMore: false })
      },
      (e: unknown) => {
        if (ac.signal.aborted || isAbort(e)) return
        setState({ key, ...EMPTY, status: 'error', error: describeError(e) })
      },
    )
    return () => ac.abort()
  }, [node, hideHidden, key])

  const loadMore = useCallback((): Promise<readonly LargestFile[] | null> => {
    if (busy.current) return busy.current
    const ac = abort.current
    const cursor = cursorRef.current
    if (!ac || ac.signal.aborted || !cursor) return Promise.resolve([])
    setState((s) => ({ ...s, loadingMore: true, moreError: null }))
    const request = fetchLargestPage({ ...filter.current, cursor }, ac.signal).then(
      (res): readonly LargestFile[] | null => {
        busy.current = null
        if (ac.signal.aborted) return []
        cursorRef.current = res.next_cursor ?? null
        const had = new Set(shown.current.map(rowKey))
        const added = res.items.filter((i) => !had.has(rowKey(i)))
        shown.current = appendUnique(shown.current, res.items)
        setState((s) => ({ ...s, items: shown.current, cursor: res.next_cursor ?? null, loadingMore: false }))
        return added
      },
      (e: unknown): readonly LargestFile[] | null => {
        busy.current = null
        if (ac.signal.aborted || isAbort(e)) return []
        setState((s) => ({ ...s, loadingMore: false, moreError: describeError(e) }))
        return null
      },
    )
    busy.current = request
    return request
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
