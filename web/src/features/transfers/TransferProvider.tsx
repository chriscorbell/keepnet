import { createContext, useContext, useMemo, useSyncExternalStore, type ReactNode } from 'react'
import { createTransferStore } from './jobs'
import type { Job, TransferStore } from './types'

interface Transfers {
  jobs: readonly Job[]
  store: TransferStore
}

const Ctx = createContext<Transfers | null>(null)

/** Owns the one job store of the app and re-renders consumers when any job changes. */
export function TransferProvider({ children }: { children: ReactNode }) {
  const store = useMemo(() => createTransferStore(), [])
  const jobs = useSyncExternalStore(store.subscribe, store.getSnapshot)
  const value = useMemo(() => ({ jobs, store }), [jobs, store])
  return <Ctx.Provider value={value}>{children}</Ctx.Provider>
}

export function useTransfers(): Transfers {
  const v = useContext(Ctx)
  if (!v) throw new Error('useTransfers outside TransferProvider')
  return v
}
