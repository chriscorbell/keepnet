import { useCallback, useEffect, useMemo, useSyncExternalStore } from 'react'
import { describeError } from '../../api/client'
import type { Pin } from '../../proto/generated'
import { useNotices } from '../fileops/FileOpsProvider'
import * as api from './api'

export interface PinsApi {
  pins: readonly Pin[]
  status: 'loading' | 'ready' | 'error'
  pin(node: string, path: string): Promise<void>
  unpin(id: number): Promise<void>
  findPin(node: string, path: string): Pin | undefined
}

interface State {
  pins: readonly Pin[]
  status: 'idle' | 'loading' | 'ready' | 'error'
}

let state: State = { pins: [], status: 'idle' }
let consumers = 0
let generation = 0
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

/** Forgets everything (sign-out, tests). */
export function resetPins(): void {
  generation++
  set({ pins: [], status: 'idle' })
}

export function findPinIn(pins: readonly Pin[], node: string, path: string): Pin | undefined {
  return pins.find((p) => p.node === node && p.path === path)
}

/** Pinned folders, shared app-wide (module-level store, no provider). Loaded once on first use. */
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
    async (node: string, path: string) => {
      if (findPinIn(state.pins, node, path)) return
      try {
        const created = await api.createPin(node, path)
        if (!findPinIn(state.pins, node, path)) set({ pins: [...state.pins, created], status: 'ready' })
      } catch (e) {
        notices.error(`Couldn't pin that folder. ${describeError(e)}`)
      }
    },
    [notices],
  )

  const unpin = useCallback(
    async (id: number) => {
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
        notices.error(`Couldn't unpin ${gone.name}. ${describeError(e)}`)
      }
    },
    [notices],
  )

  const findPin = useCallback((node: string, path: string) => findPinIn(snapshot.pins, node, path), [snapshot.pins])

  return useMemo(
    () => ({
      pins: snapshot.pins,
      status: snapshot.status === 'idle' ? 'loading' : snapshot.status,
      pin,
      unpin,
      findPin,
    }),
    [snapshot, pin, unpin, findPin],
  )
}
