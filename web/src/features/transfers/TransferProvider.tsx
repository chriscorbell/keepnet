import { createContext, useContext, useEffect, useMemo, useSyncExternalStore, type ReactNode } from 'react'
import { addLeaveBlocker } from '../../app/unsaved'
import { createTransferStore, isActive } from './jobs'
import { getServerJobs, pollFailures, refreshServerJobs, resetServerJobs, subscribeServerJobs } from './server'
import type { Job, TransferStore } from './types'

interface Transfers {
  jobs: readonly Job[]
  store: TransferStore
}

const Ctx = createContext<Transfers | null>(null)

/** How often the hub's jobs are polled while one is unfinished, and while none is. */
export const POLL_BUSY_MS = 1000
export const POLL_IDLE_MS = 15_000
/** While a job only waits for a conflict answer: an answer from another tab shows up soon enough. */
export const POLL_ANSWER_MS = 5000
/** Longest wait between polls while the hub doesn't answer. */
export const POLL_MAX_BACKOFF_MS = 60_000

/** Jobs that change by themselves: paused jobs and jobs waiting for an answer don't. */
const moving = (state: string) => state === 'queued' || state === 'running' || state === 'waiting_node'

/** The wait before the next poll: quick while a job moves, slow otherwise, longer after failures. */
export function pollDelay(base: number, failures: number): number {
  if (failures === 0) return base
  return Math.min(POLL_MAX_BACKOFF_MS, Math.max(base, POLL_BUSY_MS * 2 ** failures))
}

/** Owns the one job store of the app and re-renders consumers when any job changes. */
export function TransferProvider({ children }: { children: ReactNode }) {
  const store = useMemo(() => createTransferStore(), [])
  // Closing or reloading the tab would cut uploads and copies short: the browser asks first.
  // Jobs on the hub keep going without the tab, so only this tab's own jobs count.
  useEffect(() => addLeaveBlocker(() => store.getSnapshot().some((j) => j.serverId === null && isActive(j))), [store])

  // Mirror the hub's jobs: poll quickly while one is moving, slowly otherwise, less often while the
  // hub doesn't answer, not while the tab is hidden, and right away when something changes the
  // list or the tab comes back. The provider only exists while signed in (it sits inside the sign-in gate), so this stops with it.
  useEffect(() => {
    let timer: number | undefined
    let stopped = false

    const schedule = () => {
      window.clearTimeout(timer)
      if (stopped || document.visibilityState !== 'visible') return
      const list = getServerJobs()
      const base = list.some((j) => moving(j.state))
        ? POLL_BUSY_MS
        : list.some((j) => j.state === 'needs_answer')
          ? POLL_ANSWER_MS
          : POLL_IDLE_MS
      timer = window.setTimeout(poll, pollDelay(base, pollFailures()))
    }
    const poll = () => {
      window.clearTimeout(timer)
      void refreshServerJobs().then(schedule)
    }
    const onVisibility = () => {
      if (document.visibilityState === 'visible') poll()
      else window.clearTimeout(timer)
    }
    const unsubscribe = subscribeServerJobs(() => {
      store.syncServerJobs(getServerJobs())
      schedule()
    })

    store.syncServerJobs(getServerJobs())
    if (document.visibilityState === 'visible') poll()
    document.addEventListener('visibilitychange', onVisibility)
    return () => {
      stopped = true
      window.clearTimeout(timer)
      document.removeEventListener('visibilitychange', onVisibility)
      unsubscribe()
      // What the session fetched goes with it.
      resetServerJobs()
    }
  }, [store])

  const jobs = useSyncExternalStore(store.subscribe, store.getSnapshot)
  const value = useMemo(() => ({ jobs, store }), [jobs, store])
  return <Ctx.Provider value={value}>{children}</Ctx.Provider>
}

export function useTransfers(): Transfers {
  const v = useContext(Ctx)
  if (!v) throw new Error('useTransfers outside TransferProvider')
  return v
}
