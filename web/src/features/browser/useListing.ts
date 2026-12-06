import { useCallback, useEffect, useState } from 'react'
import { isApiError, type ApiError } from '../../api/client'
import * as api from '../../api/endpoints'
import type { ListResponse } from '../../proto/generated'

export type Listing =
  | { status: 'idle' }
  | { status: 'loading' }
  | { status: 'ready'; data: ListResponse }
  | { status: 'error'; error: ApiError }

type Result = { key: string; data: ListResponse } | { key: string; error: ApiError }

/**
 * Loads one folder. While `enabled` is false (the node is offline) nothing is fetched; data
 * already on screen stays, and a fetch runs again when it turns true. `reload` refetches.
 */
export function useListing(node: string, path: string, enabled: boolean): Listing & { reload: () => void } {
  const [reloads, setReloads] = useState(0)
  const [result, setResult] = useState<Result | null>(null)
  const key = `${node}\n${path}`

  useEffect(() => {
    if (!enabled) return
    const ac = new AbortController()
    api
      .listDir(node, path, ac.signal)
      .then((data) => setResult({ key, data }))
      .catch((e: unknown) => {
        if (ac.signal.aborted) return
        setResult({
          key,
          error: isApiError(e) ? e : ({ code: 'internal', status: 0, message: String(e) } as ApiError),
        })
      })
    return () => ac.abort()
  }, [node, path, key, enabled, reloads])

  const reload = useCallback(() => setReloads((n) => n + 1), [])
  const current = result?.key === key ? result : null

  let listing: Listing
  if (current && 'data' in current) listing = { status: 'ready', data: current.data }
  else if (current) listing = { status: 'error', error: current.error }
  else listing = enabled ? { status: 'loading' } : { status: 'idle' }
  return { ...listing, reload }
}
