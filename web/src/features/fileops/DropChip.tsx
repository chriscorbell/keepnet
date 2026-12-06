import { useSyncExternalStore } from 'react'
import { getDropChip, subscribeDropChip } from './dropChip'
import './fileops.css'

const OFFSET_X = 14
const OFFSET_Y = 18
/** Keeps the chip on screen near the right and bottom edges. */
const MAX_WIDTH = 280

/** Draws the drag hint next to the pointer; purely visual (the target also carries the reason as its title). */
export function DropChip() {
  const chip = useSyncExternalStore(subscribeDropChip, getDropChip, getDropChip)
  if (!chip) return null
  const left = Math.max(8, Math.min(chip.x + OFFSET_X, window.innerWidth - MAX_WIDTH - 8))
  const top = Math.max(8, Math.min(chip.y + OFFSET_Y, window.innerHeight - 64))
  return (
    <div className={`drop-chip is-${chip.kind}`} data-testid="drop-chip" data-kind={chip.kind} aria-hidden="true" style={{ left, top, maxWidth: MAX_WIDTH }}>
      <span className="drop-chip-text">{chip.text}</span>
      {chip.hint && <span className="drop-chip-hint">{chip.hint}</span>}
    </div>
  )
}
