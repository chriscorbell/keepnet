// STUB (owner: W1). Final exports and signatures; W1 replaces the bodies.
import { createContext, useContext, type ReactNode } from 'react'
import type { Job, TransferStore } from './types'

const Ctx = createContext<{ jobs: readonly Job[]; store: TransferStore } | null>(null)

export function TransferProvider({ children }: { children: ReactNode }) {
  return <Ctx.Provider value={null}>{children}</Ctx.Provider>
}

export function useTransfers(): { jobs: readonly Job[]; store: TransferStore } {
  const v = useContext(Ctx)
  if (!v) throw new Error('useTransfers outside TransferProvider')
  return v
}
