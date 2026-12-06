import { createContext, use, useCallback, useEffect, useMemo, useState, type ReactNode } from 'react'
import { describeError } from '../../api/client'
import * as api from '../../api/endpoints'
import type { NodeSummary } from '../../proto/generated'

export const NODE_POLL_MS = 5000

interface NodesValue {
  nodes: NodeSummary[]
  /** `loading` until the first answer. Later failures keep the last list. */
  status: 'loading' | 'ready' | 'error'
  error: string | null
  refresh: () => void
}

const NodesContext = createContext<NodesValue | null>(null)

export function useNodes(): NodesValue {
  const value = use(NodesContext)
  if (!value) throw new Error('useNodes outside NodesProvider')
  return value
}

/** Polls the node list every 5 s, pausing while the tab is hidden. */
export function NodesProvider({ children }: { children: ReactNode }) {
  const [nodes, setNodes] = useState<NodeSummary[]>([])
  const [status, setStatus] = useState<NodesValue['status']>('loading')
  const [error, setError] = useState<string | null>(null)
  const [tick, setTick] = useState(0)

  useEffect(() => {
    let timer: number | undefined
    let ac: AbortController | null = null
    let stopped = false

    const load = async () => {
      ac?.abort()
      ac = new AbortController()
      try {
        const list = await api.listNodes(ac.signal)
        if (stopped) return
        setNodes(list.nodes)
        setStatus('ready')
        setError(null)
      } catch (e) {
        if (stopped || ac.signal.aborted) return
        setError(describeError(e))
        setStatus((s) => (s === 'ready' ? s : 'error'))
      }
    }
    const schedule = () => {
      window.clearInterval(timer)
      timer = window.setInterval(() => {
        if (document.visibilityState === 'visible') void load()
      }, NODE_POLL_MS)
    }
    const onVisibility = () => {
      if (document.visibilityState === 'visible') {
        void load()
        schedule()
      }
    }
    void load()
    schedule()
    document.addEventListener('visibilitychange', onVisibility)
    return () => {
      stopped = true
      ac?.abort()
      window.clearInterval(timer)
      document.removeEventListener('visibilitychange', onVisibility)
    }
  }, [tick])

  const refresh = useCallback(() => setTick((n) => n + 1), [])
  const value = useMemo(() => ({ nodes, status, error, refresh }), [nodes, status, error, refresh])
  return <NodesContext value={value}>{children}</NodesContext>
}
