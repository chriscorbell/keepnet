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

const NO_NODES: readonly NodeSummary[] = []

/** The known nodes, or none outside a NodesProvider (for code that only needs them for cross-node checks). */
export function useNodeList(): readonly NodeSummary[] {
  return use(NodesContext)?.nodes ?? NO_NODES
}

let known: readonly NodeSummary[] = NO_NODES

/** The node list as last polled, for code that isn't a component (file operations checking a paste). */
export function getKnownNodes(): readonly NodeSummary[] {
  return known
}

/** Polls the node list every 5 s, pausing while the tab is hidden. */
export function NodesProvider({ children }: { children: ReactNode }) {
  const [nodes, setNodes] = useState<NodeSummary[]>([])
  const [status, setStatus] = useState<NodesValue['status']>('loading')
  const [error, setError] = useState<string | null>(null)
  const [tick, setTick] = useState(0)

  useEffect(() => {
    known = nodes
  }, [nodes])

  useEffect(() => {
    let timer: number | undefined
    let current: AbortController | null = null
    let stopped = false

    const load = async () => {
      // Each call owns its controller, so a superseded call can only abort itself.
      current?.abort()
      const ac = new AbortController()
      current = ac
      try {
        const list = await api.listNodes(ac.signal)
        if (stopped || ac.signal.aborted) return
        setNodes(list.nodes)
        setStatus('ready')
        setError(null)
      } catch (e) {
        if (stopped || ac.signal.aborted || (e instanceof DOMException && e.name === 'AbortError')) return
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
      current?.abort()
      window.clearInterval(timer)
      document.removeEventListener('visibilitychange', onVisibility)
    }
  }, [tick])

  const refresh = useCallback(() => setTick((n) => n + 1), [])
  const value = useMemo(() => ({ nodes, status, error, refresh }), [nodes, status, error, refresh])
  return <NodesContext value={value}>{children}</NodesContext>
}
