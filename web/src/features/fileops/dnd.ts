// STUB (owner: W2a).
import type { DragEvent } from 'react'
import type { FileEntry } from '../../proto/generated'

/** Marks a drag that started on Keepnet items (alongside the DownloadURL drag-out data). */
export const INTERNAL_DRAG_MIME = 'application/x-keepnet-items'

/** Call from an entry's dragstart (after the drag-out payload is set). */
export function startInternalDrag(dt: DataTransfer, node: string, sourceDir: string, entries: readonly FileEntry[]): void {
  void dt
  void node
  void sourceDir
  void entries
}

/** Call from dragend. */
export function endInternalDrag(): void {}

/** True while the drag carries Keepnet items (not files from the desktop). */
export function isInternalDrag(dt: DataTransfer | null): boolean {
  return dt?.types.includes(INTERNAL_DRAG_MIME) ?? false
}

export interface DropTarget {
  node: string
  /** Wire path of the folder items are dropped into. */
  dir: string
}

export interface DropTargetProps {
  onDragEnter: (e: DragEvent) => void
  onDragOver: (e: DragEvent) => void
  onDragLeave: (e: DragEvent) => void
  onDrop: (e: DragEvent) => void
}

/**
 * Makes an element a drop target for Keepnet items: same node moves (a modifier copies);
 * other nodes are refused with a reason until M5. `state` drives the highlight; `reason` is
 * shown as the title while an invalid drag hovers.
 */
export function useDropTarget(target: DropTarget | null): {
  handlers: DropTargetProps
  state: 'idle' | 'valid' | 'invalid'
  reason: string | null
} {
  void target
  const noop = () => undefined
  return { handlers: { onDragEnter: noop, onDragOver: noop, onDragLeave: noop, onDrop: noop }, state: 'idle', reason: null }
}
