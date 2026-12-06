import { useSyncExternalStore } from 'react'
import { parseRoute, type Route } from './router'

const NAVIGATE_EVENT = 'keepnet:navigate'

function subscribe(onChange: () => void): () => void {
  window.addEventListener('popstate', onChange)
  window.addEventListener(NAVIGATE_EVENT, onChange)
  return () => {
    window.removeEventListener('popstate', onChange)
    window.removeEventListener(NAVIGATE_EVENT, onChange)
  }
}

const snapshot = (): string => window.location.pathname + window.location.search

/** Pushes (or replaces) a history entry and tells subscribers. */
export function navigate(to: string, opts: { replace?: boolean } = {}): void {
  if (to === snapshot()) return
  if (opts.replace) window.history.replaceState(null, '', to)
  else window.history.pushState(null, '', to)
  window.dispatchEvent(new Event(NAVIGATE_EVENT))
}

/** The current `pathname + search`, updating on pushState, replaceState and popstate. */
export function useLocationKey(): string {
  return useSyncExternalStore(subscribe, snapshot)
}

export function useRoute(): Route {
  const key = useLocationKey()
  const q = key.indexOf('?')
  return parseRoute(q === -1 ? key : key.slice(0, q))
}
