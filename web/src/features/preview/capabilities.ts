import { useEffect, useSyncExternalStore } from 'react'
import { getPreviewCapabilities } from '../../api/endpoints'
import type { PreviewCapabilities } from '../../proto/generated'

export type CapabilitiesState =
  | { status: 'idle' }
  | { status: 'loading' }
  | { status: 'ready'; caps: PreviewCapabilities }
  | { status: 'error' }

let state: CapabilitiesState = { status: 'idle' }
/** Bumped by a reset, so an answer to a request from before it is ignored. */
let generation = 0
const listeners = new Set<() => void>()

function set(next: CapabilitiesState) {
  state = next
  for (const l of listeners) l()
}

/** Fetches the hub's preview capabilities once; a failure can be retried by asking again. */
export function loadCapabilities(): void {
  if (state.status === 'loading' || state.status === 'ready') return
  set({ status: 'loading' })
  const mine = generation
  getPreviewCapabilities().then(
    (caps) => {
      if (mine === generation) set({ status: 'ready', caps })
    },
    () => {
      if (mine === generation) set({ status: 'error' })
    },
  )
}

/** Forgets what was fetched (a new session, or tests). */
export function resetCapabilities(): void {
  generation++
  set({ status: 'idle' })
}

const subscribe = (cb: () => void) => {
  listeners.add(cb)
  return () => listeners.delete(cb)
}

/** The hub's preview capabilities, fetched on first use and kept for the rest of the session. */
export function usePreviewCapabilities(): CapabilitiesState {
  const current = useSyncExternalStore(subscribe, () => state)
  useEffect(() => {
    if (state.status === 'idle' || state.status === 'error') loadCapabilities()
  }, [])
  return current
}

/** Why a feature is turned off on this hub, or null when it isn't. */
export function disabledReason(caps: PreviewCapabilities | undefined, feature: PreviewCapabilities['disabled'][number]['feature']): string | null {
  return caps?.disabled.find((d) => d.feature === feature)?.reason ?? null
}

/** The lower-case extension of a file name without the dot, or '' when there is none. */
export function extensionOf(name: string): string {
  const dot = name.lastIndexOf('.')
  return dot <= 0 ? '' : name.slice(dot + 1).toLowerCase()
}
