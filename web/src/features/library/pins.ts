import { useCallback, useEffect, useMemo, useSyncExternalStore } from 'react'
import { describeError } from '../../api/client'
import { baseName } from '../../app/paths'
import type { EntryKind, Pin } from '../../proto/generated'
import { useNotices } from '../fileops/FileOpsProvider'
import * as api from './api'

export interface PinsApi {
  pins: readonly Pin[]
  status: 'loading' | 'ready' | 'error'
  /** Stars a folder (or, with `kind` `file`, a file). Shows at once; taken back if the hub refuses. */
  pin(node: string, path: string, kind?: StarKind): Promise<void>
  unpin(id: number): Promise<void>
  /** Stars the item, or removes it from Starred when it already is. */
  toggle(node: string, path: string, kind?: StarKind): Promise<void>
  findPin(node: string, path: string): Pin | undefined
}

/** What can be starred: folders and files (never sockets and the like). */
export type StarKind = Extract<EntryKind, 'dir' | 'file'>

interface State {
  pins: readonly Pin[]
  status: 'idle' | 'loading' | 'ready' | 'error'
}

let state: State = { pins: [], status: 'idle' }
let consumers = 0
let generation = 0
/** Stars that are on screen before the hub has answered get ids from here (below zero, so never a real id). */
let tempId = 0
/** Stand-in ids whose star was taken back before the hub answered: the star's real id is deleted once it exists. */
const cancelled = new Set<number>()
/** The real id the hub gave a cancelled stand-in (null: it never existed). */
const createdFor = new Map<number, number | null>()
/** The hub work of each item (machine and path), one step at a time and in the order it was asked. */
const chains = new Map<string, Promise<void>>()
const listeners = new Set<() => void>()

function set(next: State): void {
  state = next
  for (const l of [...listeners]) l()
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

/** Loads the pin list unless it is loaded (or loading) already. */
function ensureLoaded(): void {
  if (state.status !== 'idle' && state.status !== 'error') return
  const mine = ++generation
  set({ pins: state.pins, status: 'loading' })
  api.listPins().then(
    (res) => {
      if (mine === generation) set({ pins: res.pins, status: 'ready' })
    },
    () => {
      if (mine === generation) set({ pins: state.pins, status: 'error' })
    },
  )
}

/** Asks the hub for the list again (after a failure that left the screen unsure). */
function ensureReloaded(): void {
  const mine = ++generation
  api.listPins().then(
    (res) => {
      if (mine === generation) set({ pins: res.pins, status: 'ready' })
    },
    () => undefined,
  )
}

/** Forgets everything (sign-out, tests). */
export function resetPins(): void {
  generation++
  set({ pins: [], status: 'idle' })
}

const itemOf = (node: string, path: string) => `${node}\n${path}`

/**
 * Runs `task` after everything asked before it for the same item has finished. The hub makes a star
 * the first time and answers later creates of the same item with that star, so a create, a delete
 * and another create of one item must reach it in order, whatever the screen showed meanwhile.
 * `task` handles its own errors.
 */
function inOrder(key: string, task: () => Promise<void>): Promise<void> {
  const run = (chains.get(key) ?? Promise.resolve()).then(task)
  chains.set(key, run)
  void run.then(() => {
    if (chains.get(key) === run) chains.delete(key)
  })
  return run
}

export function findPinIn(pins: readonly Pin[], node: string, path: string): Pin | undefined {
  return pins.find((p) => p.node === node && p.path === path)
}

/** Starred folders and files (the API calls them pins), shared app-wide (module-level store, no provider). Loaded once on first use. */
export function usePins(): PinsApi {
  const snapshot = useSyncExternalStore(subscribe, () => state)
  const notices = useNotices()

  useEffect(() => {
    consumers++
    ensureLoaded()
    return () => {
      consumers--
      // Nobody is looking any more (signed out): drop the list so the next user starts clean.
      if (consumers === 0) resetPins()
    }
  }, [])

  const pin = useCallback(
    (node: string, path: string, kind: StarKind = 'dir'): Promise<void> => {
      if (findPinIn(state.pins, node, path)) return Promise.resolve()
      // Optimistic: the star shows now, with a stand-in id until the hub answers.
      const temp: Pin = {
        id: --tempId,
        node,
        path,
        name: baseName(path) || node,
        kind,
        category: kind === 'dir' ? 'folder' : 'other',
        created_at_ms: Date.now(),
      }
      set({ pins: [...state.pins, temp], status: state.status === 'idle' ? 'ready' : state.status })
      return inOrder(itemOf(node, path), async () => {
        // Taken back before its turn came: the hub never hears of it.
        if (cancelled.has(temp.id)) {
          createdFor.set(temp.id, null)
          return
        }
        try {
          const created = await api.createPin(node, path, kind)
          if (cancelled.has(temp.id)) {
            createdFor.set(temp.id, created.id)
            return
          }
          // The list may have been reloaded meanwhile (dropping the stand-in, or already holding the real one).
          const next = state.pins.some((p) => p.id === temp.id)
            ? state.pins.map((p) => (p.id === temp.id ? created : p))
            : findPinIn(state.pins, node, path)
              ? state.pins
              : [...state.pins, created]
          set({ pins: next, status: state.status })
        } catch (e) {
          if (cancelled.has(temp.id)) {
            createdFor.set(temp.id, null)
            return
          }
          set({ pins: state.pins.filter((p) => p.id !== temp.id), status: state.status })
          notices.error(`Couldn't add ${temp.name} to Starred. ${describeError(e)}`)
        }
      })
    },
    [notices],
  )

  const unpin = useCallback(
    (id: number): Promise<void> => {
      const gone = state.pins.find((p) => p.id === id)
      if (!gone) return Promise.resolve()
      const key = itemOf(gone.node, gone.path)
      // A star the hub hasn't confirmed yet (a quick second press of S): it leaves the screen now,
      // and the real one is deleted as soon as the hub has made it.
      if (id < 0) {
        if (cancelled.has(id)) return Promise.resolve()
        cancelled.add(id)
        set({ pins: state.pins.filter((p) => p.id !== id), status: state.status })
        return inOrder(key, async () => {
          const realId = createdFor.get(id) ?? null
          createdFor.delete(id)
          cancelled.delete(id)
          if (realId === null) return
          try {
            await api.deletePin(realId)
          } catch (e) {
            notices.error(`Couldn't remove ${gone.name} from Starred. ${describeError(e)}`)
            // It exists after all: show it again.
            ensureReloaded()
          }
        })
      }
      // Optimistic: drop it now, put it back (in place) if the hub says no.
      set({ pins: state.pins.filter((p) => p.id !== id), status: state.status })
      return inOrder(key, async () => {
        try {
          await api.deletePin(id)
        } catch (e) {
          // Not when the item was starred again meanwhile: the list would hold it twice.
          if (!findPinIn(state.pins, gone.node, gone.path)) {
            const restored = [...state.pins, gone].sort((a, b) => a.created_at_ms - b.created_at_ms || a.id - b.id)
            set({ pins: restored, status: state.status })
          }
          notices.error(`Couldn't remove ${gone.name} from Starred. ${describeError(e)}`)
        }
      })
    },
    [notices],
  )

  const toggle = useCallback(
    (node: string, path: string, kind: StarKind = 'dir'): Promise<void> => {
      const existing = findPinIn(state.pins, node, path)
      return existing ? unpin(existing.id) : pin(node, path, kind)
    },
    [pin, unpin],
  )

  const findPin = useCallback((node: string, path: string) => findPinIn(snapshot.pins, node, path), [snapshot.pins])

  return useMemo(
    () => ({
      pins: snapshot.pins,
      status: snapshot.status === 'idle' ? 'loading' : snapshot.status,
      pin,
      unpin,
      toggle,
      findPin,
    }),
    [snapshot, pin, unpin, toggle, findPin],
  )
}
