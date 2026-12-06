/**
 * The hint that follows the pointer while a Keepnet drag hovers a drop target ("Copy to node-b",
 * "Hold ⌘ to move", or why the drop is refused). Drop targets publish to this one store while they
 * are hovered; `DropChip` (mounted once by FileOpsProvider) draws it.
 */
export interface DropChipState {
  /** Pointer position in the viewport. */
  x: number
  y: number
  kind: 'valid' | 'invalid'
  text: string
  hint: string | null
}

let current: DropChipState | null = null
let owner: object | null = null
const listeners = new Set<() => void>()

function set(next: DropChipState | null): void {
  current = next
  for (const l of [...listeners]) l()
}

/** Shows the chip for the target `by`. */
export function showDropChip(by: object, chip: DropChipState): void {
  owner = by
  set(chip)
}

/**
 * Hides the chip when `by` still owns it. A drag enters the next target before it leaves the
 * previous one, so a late "leave" mustn't hide what the new target just showed.
 */
export function hideDropChip(by: object): void {
  if (owner !== by) return
  owner = null
  if (current) set(null)
}

/** Hides it whoever owns it (the drag ended). */
export function resetDropChip(): void {
  owner = null
  if (current) set(null)
}

export function getDropChip(): DropChipState | null {
  return current
}

export function subscribeDropChip(listener: () => void): () => void {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}
