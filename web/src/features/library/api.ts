import { request } from '../../api/client'
import type { CreatePinRequest, EntryKind, Pin, PinList, RecentAction, RecentList, RecordRecentRequest } from '../../proto/generated'
import { ROUTES } from '../../proto/generated'

export const listPins = (signal?: AbortSignal) => request<PinList>(ROUTES.pins, { signal })

export const createPin = (node: string, path: string, kind: EntryKind = 'dir') => {
  const body: CreatePinRequest = { node, path, kind }
  return request<Pin>(ROUTES.pins, { method: 'POST', json: body })
}

export const deletePin = (id: number) => request<void>(ROUTES.pin.replace('{id}', String(id)), { method: 'DELETE' })

export const listRecent = (limit?: number, signal?: AbortSignal) =>
  request<RecentList>(limit ? `${ROUTES.recent}?limit=${limit}` : ROUTES.recent, { signal })

export const clearRecent = () => request<void>(ROUTES.recent, { method: 'DELETE' })

const recentListeners = new Set<() => void>()

/** Called after a successful `recordRecent`, so open Recent views can refetch. */
export function onRecentRecorded(listener: () => void): () => void {
  recentListeners.add(listener)
  return () => {
    recentListeners.delete(listener)
  }
}

/**
 * Fire-and-forget: remember that a file was opened, previewed or downloaded through Keepnet.
 * Never throws and never waits; a failure only means the file isn't listed under Recent.
 */
export function recordRecent(node: string, path: string, action: RecentAction): void {
  const body: RecordRecentRequest = { node, path, action }
  try {
    void request<void>(ROUTES.recent, { method: 'POST', json: body }).then(
      () => {
        for (const l of [...recentListeners]) l()
      },
      () => undefined,
    )
  } catch {
    // Recording is best effort.
  }
}
