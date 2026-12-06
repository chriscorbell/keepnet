import { useSyncExternalStore } from 'react'
import { currentUnsavedEdit, confirmDiscardEdits } from './unsaved'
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

// Each history entry the app makes carries its position, so a back or forward press that
// the user declines (unsaved edits) can be undone by walking the same distance back.
function stateIndex(state: unknown): number | null {
  const value = (state as { keepnetIdx?: unknown } | null)?.keepnetIdx
  return typeof value === 'number' ? value : null
}

let position = 0
if (typeof window !== 'undefined') {
  const known = stateIndex(window.history.state)
  if (known === null) window.history.replaceState({ ...(window.history.state as object | null), keepnetIdx: 0 }, '')
  else position = known
}

// `undoing`: a traversal we started to put the page back; `allowing`: one the user agreed to.
// `afterUndo` is the agreed trip, held back until the undoing one has arrived (they must not overlap).
let undoing = false
let allowing = false
let afterUndo: (() => void) | null = null

if (typeof window !== 'undefined') {
  // Registered before any component subscribes, so it sees popstate first and can hold it back.
  window.addEventListener('popstate', (e) => {
    const next = stateIndex(e.state)
    if (undoing) {
      undoing = false
      e.stopImmediatePropagation()
      const go = afterUndo
      afterUndo = null
      go?.()
      return
    }
    if (allowing) {
      allowing = false
      if (next !== null) position = next
      return
    }
    if (next === null || next === position || currentUnsavedEdit() === null) {
      if (next !== null) position = next
      return
    }
    // Leaving with unsaved edits: put the URL back now, ask, and go again if the user agrees.
    e.stopImmediatePropagation()
    const delta = next - position
    undoing = true
    window.history.go(-delta)
    void confirmDiscardEdits().then((ok) => {
      if (!ok) return
      const again = () => {
        allowing = true
        window.history.go(delta)
      }
      if (undoing) afterUndo = again
      else again()
    })
  })
}

function go(to: string, opts: { replace?: boolean }): void {
  if (to === snapshot()) return
  if (opts.replace) window.history.replaceState({ keepnetIdx: position }, '', to)
  else {
    position += 1
    window.history.pushState({ keepnetIdx: position }, '', to)
  }
  window.dispatchEvent(new Event(NAVIGATE_EVENT))
}

/**
 * Pushes (or replaces) a history entry and tells subscribers. While a text edit is unsaved it
 * asks whether to discard it first.
 */
export function navigate(to: string, opts: { replace?: boolean } = {}): void {
  if (to === snapshot()) return
  if (currentUnsavedEdit() === null) {
    go(to, opts)
    return
  }
  void confirmDiscardEdits().then((ok) => {
    if (ok) go(to, opts)
  })
}

/**
 * Replaces the current history entry without asking about unsaved edits. Only for tidying the
 * address of the page that stays on screen (a one-time hint that was used), never for leaving it.
 */
export function replaceLocation(to: string): void {
  go(to, { replace: true })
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
