import { useCallback, useEffect, useSyncExternalStore } from 'react'
import { describeError } from '../../api/client'
import type { RecentItem } from '../../proto/generated'
import * as api from './api'

interface State {
  items: readonly RecentItem[]
  status: 'loading' | 'ready' | 'error'
  error: string | null
}

let state: State = { items: [], status: 'loading', error: null }
const listeners = new Set<() => void>()

function set(next: State): void {
  state = next
  for (const l of [...listeners]) l()
}

let generation = 0
function load(): void {
  const mine = ++generation
  api.listRecent().then(
    (res) => {
      if (mine === generation) set({ items: res.items, status: 'ready', error: null })
    },
    (e: unknown) => {
      if (mine === generation) set({ items: state.items, status: state.items.length ? 'ready' : 'error', error: describeError(e) })
    },
  )
}

/** Forgets everything (tests). */
export function resetRecent(): void {
  generation++
  set({ items: [], status: 'loading', error: null })
}

/**
 * The recent files, newest first. Refetches when a component using this mounts and after
 * `recordRecent` succeeds. `max` trims what's returned (the sidebar shows a handful).
 */
export function useRecent(max?: number): State & { items: readonly RecentItem[]; refresh: () => void; clear: () => Promise<void> } {
  const snapshot = useSyncExternalStore(
    (l) => {
      listeners.add(l)
      return () => {
        listeners.delete(l)
      }
    },
    () => state,
  )

  useEffect(() => {
    load()
    return api.onRecentRecorded(load)
  }, [])

  const clear = useCallback(async () => {
    await api.clearRecent()
    set({ items: [], status: 'ready', error: null })
  }, [])

  return { ...snapshot, items: max ? snapshot.items.slice(0, max) : snapshot.items, refresh: load, clear }
}
