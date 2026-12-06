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
/** Longest wait between polls while the hub doesn't answer. */
export const POLL_MAX_BACKOFF_MS = 60_000

/** Jobs that change by themselves: paused jobs and jobs waiting for an answer don't. */
const moving = (state: string) => state === 'queued' || state === 'running' || state === 'waiting_node'

/** The wait before the next poll: quick while a job moves, slow otherwise, longer after failures. */
export function pollDelay(busy: boolean, failures: number): number {
  const base = busy ? POLL_BUSY_MS : POLL_IDLE_MS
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
      const busy = getServerJobs().some((j) => moving(j.state))
      timer = window.setTimeout(poll, pollDelay(busy, pollFailures()))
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
