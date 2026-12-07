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
/** Creates still on their way to the hub, by stand-in id: resolves to the real id (null when it failed). */
const cancelled = new Set<number>()
const pendingCreates = new Map<number, Promise<number | null>>()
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
    async (node: string, path: string, kind: StarKind = 'dir') => {
      if (findPinIn(state.pins, node, path)) return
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
      const request = api.createPin(node, path, kind)
      pendingCreates.set(
        temp.id,
        request.then(
          (p) => p.id,
          () => null,
        ),
      )
      try {
        const created = await request
        if (cancelled.has(temp.id)) return
        // The list may have been reloaded meanwhile (dropping the stand-in, or already holding the real one).
        const next = state.pins.some((p) => p.id === temp.id)
          ? state.pins.map((p) => (p.id === temp.id ? created : p))
          : findPinIn(state.pins, node, path)
            ? state.pins
            : [...state.pins, created]
        set({ pins: next, status: state.status })
      } catch (e) {
        set({ pins: state.pins.filter((p) => p.id !== temp.id), status: state.status })
        if (cancelled.has(temp.id)) return
        notices.error(`Couldn't add ${temp.name} to Starred. ${describeError(e)}`)
      } finally {
        pendingCreates.delete(temp.id)
      }
    },
    [notices],
  )

  const unpin = useCallback(
    async (id: number) => {
      // A star the hub hasn't confirmed yet (a quick second press of S): it leaves the screen now,
      // and the real one is deleted as soon as the hub has made it.
      if (id < 0) {
        const pending = pendingCreates.get(id)
        if (!pending || cancelled.has(id)) return
        cancelled.add(id)
        const standIn = state.pins.find((p) => p.id === id)
        set({ pins: state.pins.filter((p) => p.id !== id), status: state.status })
        const realId = await pending
        cancelled.delete(id)
        if (realId === null) return
        try {
          await api.deletePin(realId)
        } catch (e) {
          notices.error(`Couldn't remove ${standIn?.name ?? 'that item'} from Starred. ${describeError(e)}`)
          // It exists after all: show it again.
          void ensureReloaded()
        }
        return
      }
      const before = state.pins
      const gone = before.find((p) => p.id === id)
      if (!gone) return
      // Optimistic: drop it now, put it back (in place) if the hub says no.
      set({ pins: before.filter((p) => p.id !== id), status: state.status })
      try {
        await api.deletePin(id)
      } catch (e) {
        if (!state.pins.some((p) => p.id === id)) {
          const restored = [...state.pins, gone].sort((a, b) => a.created_at_ms - b.created_at_ms || a.id - b.id)
          set({ pins: restored, status: state.status })
        }
        notices.error(`Couldn't remove ${gone.name} from Starred. ${describeError(e)}`)
      }
    },
    [notices],
  )

  const toggle = useCallback(
    async (node: string, path: string, kind: StarKind = 'dir') => {
      const existing = findPinIn(state.pins, node, path)
      if (existing) await unpin(existing.id)
      else await pin(node, path, kind)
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
