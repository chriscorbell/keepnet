/**
 * The owner's preferences: show hidden files, theme, sort, the default view, remembered folder
 * views and per-node start folders. The hub keeps them (`/api/v1/prefs`), so they follow the user
 * across devices and survive a reload or signing out and back in. localStorage holds a copy only
 * to paint the first frame before the hub answers; it is never the source of truth.
 *
 * Changes apply locally at once and go to the hub in the background. A change the hub hasn't
 * confirmed yet is kept and re-applied over whatever the hub answers, so a reload or a poll never
 * undoes what the user just chose.
 */
import { useEffect, useSyncExternalStore } from 'react'
import { request } from '../api/client'
import {
  PREFS_MAX_FOLDER_VIEWS,
  ROUTES,
  type PrefFolderView,
  type Prefs,
  type PrefsPatch,
  type PrefsResponse,
  type PrefView,
} from '../proto/generated'
import { readStorage, writeStorage } from './storage'

const CACHE_KEY = 'keepnet:prefs'
/** Read once, to carry settings from before prefs lived on the hub. */
const LEGACY_THEME = 'keepnet:theme'
const LEGACY_SORT = 'keepnet:sort'

export const DEFAULT_PREFS: Prefs = {
  show_hidden: false,
  theme: null,
  sort: null,
  default_view: null,
  folder_views: [],
  start_folders: {},
  details_open: false,
}

function normalize(raw: Partial<Prefs> | null | undefined): Prefs {
  const p = raw ?? {}
  return {
    show_hidden: p.show_hidden === true,
    theme: p.theme === 'light' || p.theme === 'dark' ? p.theme : null,
    sort: p.sort && typeof p.sort === 'object' ? p.sort : null,
    default_view: p.default_view === 'grid' || p.default_view === 'list' ? p.default_view : null,
    folder_views: Array.isArray(p.folder_views) ? p.folder_views : [],
    start_folders: p.start_folders && typeof p.start_folders === 'object' ? p.start_folders : {},
    details_open: p.details_open === true,
  }
}

function readCache(): Prefs {
  try {
    const cached = readStorage(CACHE_KEY)
    if (cached) return normalize(JSON.parse(cached) as Partial<Prefs>)
  } catch {
    // Corrupt cache: fall through to the defaults.
  }
  const legacy: Partial<Prefs> = {}
  if (readStorage(LEGACY_THEME) === 'light') legacy.theme = 'light'
  try {
    const sort = JSON.parse(readStorage(LEGACY_SORT) ?? 'null') as Prefs['sort']
    if (sort) legacy.sort = sort
  } catch {
    // Ignore.
  }
  return normalize(legacy)
}

function applyPatch(prefs: Prefs, patch: PrefsPatch): Prefs {
  const next = { ...prefs }
  if (patch.show_hidden !== undefined) next.show_hidden = patch.show_hidden
  if (patch.theme !== undefined) next.theme = patch.theme
  if (patch.sort !== undefined) next.sort = patch.sort
  if (patch.default_view !== undefined) next.default_view = patch.default_view
  if (patch.folder_views !== undefined) next.folder_views = patch.folder_views
  if (patch.start_folders !== undefined) next.start_folders = patch.start_folders
  if (patch.details_open !== undefined) next.details_open = patch.details_open
  return next
}

let current: Prefs = readCache()
/** Whether the hub has answered once in this page's life. */
let loaded = false
/** Changes not yet confirmed by the hub, merged into one patch. */
let pending: PrefsPatch | null = null
let sending = false
const listeners = new Set<() => void>()

function publish(next: Prefs): void {
  current = next
  writeStorage(CACHE_KEY, JSON.stringify(next))
  // The theme also goes under its own key, which first paint reads before any script module runs.
  writeStorage(LEGACY_THEME, next.theme ?? 'dark')
  listeners.forEach((l) => l())
}

export function getPrefs(): Prefs {
  return current
}

/** True once the hub's copy arrived (until then `getPrefs` is the first-paint cache). */
export function prefsLoaded(): boolean {
  return loaded
}

export function subscribePrefs(listener: () => void): () => void {
  listeners.add(listener)
  return () => listeners.delete(listener)
}

/** The preferences, re-rendering on every change. */
export function usePrefs(): Prefs {
  return useSyncExternalStore(subscribePrefs, getPrefs, getPrefs)
}

/** Sends pending changes, one request at a time. A failure keeps them for the next try. */
async function flush(): Promise<void> {
  if (sending || !pending) return
  sending = true
  const patch = pending
  pending = null
  let failed = false
  try {
    const res = await request<PrefsResponse>(ROUTES.prefs, { method: 'PATCH', json: patch })
    loaded = true
    // Anything changed while this was in flight is applied again on top of the hub's answer.
    publish(pending ? applyPatch(normalize(res.prefs), pending) : normalize(res.prefs))
  } catch {
    // Offline or signed out: keep the change (merged under any newer one). The next change or the
    // next load (the tab coming back into view, signing in) tries again.
    pending = { ...patch, ...(pending ?? {}) }
    failed = true
  } finally {
    sending = false
  }
  if (pending && !failed) void flush()
}

/** Changes preferences now (and on the hub in the background). */
export function updatePrefs(patch: PrefsPatch): void {
  pending = { ...(pending ?? {}), ...patch }
  publish(applyPatch(current, patch))
  void flush()
}

/** Fetches the hub's copy. Changes the hub hasn't confirmed yet stay applied on top. */
export async function loadPrefs(signal?: AbortSignal): Promise<void> {
  if (pending) {
    // Our own change is on its way: its answer carries the hub's full copy.
    await flush()
    if (!pending) return
  }
  const res = await request<PrefsResponse>(ROUTES.prefs, { signal })
  if (signal?.aborted) return
  loaded = true
  publish(pending ? applyPatch(normalize(res.prefs), pending) : normalize(res.prefs))
}

/**
 * Keeps the preferences in step with the hub while signed in: loads them on mount (every
 * sign-in mounts the app anew) and again whenever the tab comes back into view, so a change made
 * on another device shows up here. Mount once, inside the signed-in app.
 */
export function usePrefsSync(): void {
  useEffect(() => {
    let ac = new AbortController()
    const load = () => {
      ac.abort()
      ac = new AbortController()
      loadPrefs(ac.signal).catch(() => undefined)
    }
    const onVisible = () => {
      if (document.visibilityState === 'visible') load()
    }
    load()
    document.addEventListener('visibilitychange', onVisible)
    return () => {
      ac.abort()
      document.removeEventListener('visibilitychange', onVisible)
    }
  }, [])
}

// --- Helpers for single settings ---------------------------------------------------------------

/** The view remembered for one folder, or null when none was chosen. */
export function folderViewOf(prefs: Prefs, nodeId: string, path: string): PrefView | null {
  for (let i = prefs.folder_views.length - 1; i >= 0; i--) {
    const v = prefs.folder_views[i]!
    if (v.node_id === nodeId && v.path === path) return v.view
  }
  return null
}

/** Remembers the view of one folder (most recent last, oldest dropped past the cap). */
export function setFolderView(nodeId: string, path: string, view: PrefView): void {
  const rest = current.folder_views.filter((v) => !(v.node_id === nodeId && v.path === path))
  const next: PrefFolderView[] = [...rest, { node_id: nodeId, path, view }].slice(-PREFS_MAX_FOLDER_VIEWS)
  updatePrefs({ folder_views: next })
}

/** Sets (or, with null, clears) the folder a node opens at. */
export function setStartFolder(nodeId: string, path: string | null): void {
  const next = { ...current.start_folders }
  if (path === null) delete next[nodeId]
  else next[nodeId] = path
  updatePrefs({ start_folders: next })
}

/** Test hook: forget everything, as on a fresh page load with the given cache. */
export function resetPrefsForTest(prefs: Prefs = DEFAULT_PREFS): void {
  current = normalize(prefs)
  loaded = false
  pending = null
  sending = false
  listeners.forEach((l) => l())
}
