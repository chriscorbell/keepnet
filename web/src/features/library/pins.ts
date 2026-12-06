// STUB (owner: W3).
import type { Pin } from '../../proto/generated'

export interface PinsApi {
  pins: readonly Pin[]
  status: 'loading' | 'ready' | 'error'
  pin(node: string, path: string): Promise<void>
  unpin(id: number): Promise<void>
  findPin(node: string, path: string): Pin | undefined
}

/** Pinned folders, shared app-wide (module-level store, no provider). */
export function usePins(): PinsApi {
  return {
    pins: [],
    status: 'ready',
    pin: async () => undefined,
    unpin: async () => undefined,
    findPin: () => undefined,
  }
}
