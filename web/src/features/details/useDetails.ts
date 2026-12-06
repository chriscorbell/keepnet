import { useCallback, useEffect, useRef, useState } from 'react'
import { describeError } from '../../api/client'
import type { AuditEntry, DetailsResponse } from '../../proto/generated'
import { listActivity } from '../audit/api'
import { PAGE_SIZE } from '../audit/filters'
import { getDetails } from './api'

/** How long the selection must stay put before the pane asks the hub, so arrowing through a list stays quiet. */
export const SETTLE_MS = 150

/**
 * `value` once `key` has stopped changing for `ms`. `ready` is false while a newer value is
 * still settling (`value` is then the last settled one).
 */
export function useSettled<T>(value: T, key: string, ms: number = SETTLE_MS): { value: T; ready: boolean } {
  const [settled, setSettled] = useState({ key, value })
  const latest = useRef(value)
  useEffect(() => {
    latest.current = value
  })
  useEffect(() => {
    if (settled.key === key) return
    const timer = window.setTimeout(() => setSettled({ key, value: latest.current }), ms)
    return () => window.clearTimeout(timer)
  }, [key, ms, settled.key])
  return { value: settled.value, ready: settled.key === key }
}

export type DetailsState =
  | { status: 'idle' }
  | { status: 'loading' }
  | { status: 'ready'; response: DetailsResponse }
  | { status: 'error'; error: string }

type Answer = { key: string; response: DetailsResponse } | { key: string; error: string }

/**
 * The hub's details of one path. A new path waits for the selection to settle, aborts the
 * request in flight, and an answer already seen while this pane is mounted is reused. `version`
 * (size and mtime) makes a changed file ask again.
 */
export function useEntryDetails(node: string, path: string | null, version: string, online = true): DetailsState {
  // Online is part of the key: an answer from the index while the machine was away isn't reused
  // once it is back.
  const key = `${node}\n${path ?? ''}\n${version}\n${online ? 'on' : 'off'}`
  const [cache] = useState(() => new Map<string, DetailsResponse>())
  const [answer, setAnswer] = useState<Answer | null>(null)
  const cached = path === null ? undefined : cache.get(key)

  useEffect(() => {
    if (path === null || cache.has(key)) return
    const controller = new AbortController()
    const timer = window.setTimeout(() => {
      getDetails(node, path, controller.signal).then(
        (response) => {
          // What the index remembers (the machine is offline) is shown, not kept.
          if (!response.cached) cache.set(key, response)
          setAnswer({ key, response })
        },
        (error: unknown) => {
          if (controller.signal.aborted) return
          setAnswer({ key, error: describeError(error) })
        },
      )
    }, SETTLE_MS)
    return () => {
      window.clearTimeout(timer)
      controller.abort()
    }
  }, [node, path, key, cache])

  if (path === null) return { status: 'idle' }
  if (cached) return { status: 'ready', response: cached }
  if (answer?.key !== key) return { status: 'loading' }
  return 'response' in answer ? { status: 'ready', response: answer.response } : { status: 'error', error: answer.error }
}

export type ActivityState =
  | { status: 'idle' }
  | { status: 'loading' }
  | { status: 'ready'; entries: AuditEntry[]; more: boolean; loadingMore: boolean; moreError: string | null }
  | { status: 'error'; error: string }

interface ActivityAnswer {
  key: string
  entries: AuditEntry[]
  more: boolean
  error: string | null
  loadingMore: boolean
  moreError: string | null
}

/**
 * The audit log for one `node:/path` target, newest first, fifty at a time. Nothing is asked
 * until `enabled` (the Activity tab is showing) and the target has settled; it asks afresh each
 * time so a change made a moment ago shows up.
 */
export function useActivity(target: string | null, enabled: boolean): ActivityState & { loadMore: () => void; retry: () => void } {
  const active = enabled && target !== null
  const [answer, setAnswer] = useState<ActivityAnswer | null>(null)
  const [attempt, setAttempt] = useState(0)
  const key = `${target ?? ''}\n${attempt}`
  const latest = useRef(key)
  // Bumped by every fresh first page, so a "load more" answer for an older list is dropped.
  const generation = useRef(0)

  useEffect(() => {
    latest.current = key
    if (!active || target === null) return
    generation.current += 1
    const controller = new AbortController()
    const timer = window.setTimeout(() => {
      listActivity({ target, limit: PAGE_SIZE }, controller.signal).then(
        (res) =>
          setAnswer({ key, entries: res.entries, more: res.entries.length >= PAGE_SIZE, error: null, loadingMore: false, moreError: null }),
        (error: unknown) => {
          if (controller.signal.aborted) return
          setAnswer({ key, entries: [], more: false, error: describeError(error), loadingMore: false, moreError: null })
        },
      )
    }, SETTLE_MS)
    return () => {
      window.clearTimeout(timer)
      controller.abort()
    }
  }, [active, target, key])

  const loadMore = useCallback(() => {
    if (target === null || !answer || answer.key !== latest.current || answer.loadingMore) return
    const last = answer.entries[answer.entries.length - 1]
    if (!last) return
    const mine = answer.key
    const gen = generation.current
    const current = () => generation.current === gen
    setAnswer({ ...answer, loadingMore: true, moreError: null })
    listActivity({ target, limit: PAGE_SIZE, before: last.id }).then(
      (res) =>
        setAnswer((prev) =>
          prev && prev.key === mine && current()
            ? { ...prev, entries: [...prev.entries, ...res.entries], more: res.entries.length >= PAGE_SIZE, loadingMore: false }
            : prev,
        ),
      (error: unknown) =>
        setAnswer((prev) =>
          prev && prev.key === mine && current() ? { ...prev, loadingMore: false, moreError: describeError(error) } : prev,
        ),
    )
  }, [answer, target])

  const retry = useCallback(() => setAttempt((n) => n + 1), [])

  let state: ActivityState
  if (!active) state = { status: 'idle' }
  else if (answer?.key !== key) state = { status: 'loading' }
  else if (answer.error !== null) state = { status: 'error', error: answer.error }
  else state = { status: 'ready', entries: answer.entries, more: answer.more, loadingMore: answer.loadingMore, moreError: answer.moreError }
  return { ...state, loadMore, retry }
}
