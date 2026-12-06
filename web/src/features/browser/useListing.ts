import { useCallback, useEffect, useState } from 'react'
import { isApiError, type ApiError } from '../../api/client'
import * as api from '../../api/endpoints'
import { currentUnsavedEdit } from '../../app/unsaved'
import type { ListResponse } from '../../proto/generated'

export type Listing =
  | { status: 'loading' }
  | { status: 'ready'; data: ListResponse }
  | { status: 'error'; error: ApiError }

type Result = { key: string; data: ListResponse } | { key: string; error: ApiError }

/**
 * Loads one folder. An offline node is fetched too: the hub answers from its index
 * (`data.cached`), or with `node_offline` when the folder isn't indexed. The fetch runs again
 * whenever `online` flips, so a live listing replaces the cached one when the node comes back
 * (and the cached one replaces a live one when it drops). What's on screen stays until the new
 * answer arrives. `reload` refetches.
 */
export function useListing(node: string, path: string, online: boolean): Listing & { reload: () => void } {
  const [reloads, setReloads] = useState(0)
  const [result, setResult] = useState<Result | null>(null)
  const key = `${node}\n${path}`

  useEffect(() => {
    const ac = new AbortController()
    api
      .listDir(node, path, ac.signal)
      .then((data) => setResult({ key, data }))
      .catch((e: unknown) => {
        if (ac.signal.aborted) return
        const error = isApiError(e) ? e : ({ code: 'internal', status: 0, message: String(e) } as ApiError)
        // A failed reload must not replace a folder that holds an open, unsaved edit with an error page.
        setResult((prev) => (prev?.key === key && 'data' in prev && currentUnsavedEdit() !== null ? prev : { key, error }))
      })
    return () => ac.abort()
  }, [node, path, key, online, reloads])

  const reload = useCallback(() => setReloads((n) => n + 1), [])
  const current = result?.key === key ? result : null

  let listing: Listing
  if (current && 'data' in current) listing = { status: 'ready', data: current.data }
  else if (current) listing = { status: 'error', error: current.error }
  else listing = { status: 'loading' }
  return { ...listing, reload }
}
