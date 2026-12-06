import { useEffect, useState, type DragEvent } from 'react'
import type { FileEntry } from '../../proto/generated'
import { useNodes } from '../nodes/nodes'
import { isInsideOrSame } from './clipboard'
import { entryBlockReason, writeBlockReason } from './permissions'
import { useFileOps } from './useFileOps'

/** Marks a drag that started on Keepnet items (alongside the DownloadURL drag-out data). */
export const INTERNAL_DRAG_MIME = 'application/x-keepnet-items'

export interface InternalDrag {
  node: string
  sourceDir: string
  entries: readonly FileEntry[]
}

// `getData` can't be read while a drag is over a target, so the drag in progress lives here too.
let currentDrag: InternalDrag | null = null
const endListeners = new Set<() => void>()

/** The Keepnet drag in progress, if any. */
export function getInternalDrag(): InternalDrag | null {
  return currentDrag
}

/** Call from an entry's dragstart (after the drag-out payload is set). */
export function startInternalDrag(dt: DataTransfer, node: string, sourceDir: string, entries: readonly FileEntry[]): void {
  currentDrag = { node, sourceDir, entries: [...entries] }
  dt.setData(INTERNAL_DRAG_MIME, JSON.stringify({ node, sourceDir, paths: entries.map((e) => e.path) }))
  dt.effectAllowed = 'copyMove'
}

/** Call from dragend. */
export function endInternalDrag(): void {
  currentDrag = null
  for (const l of [...endListeners]) l()
}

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

export type DropDecision = { state: 'idle' } | { state: 'valid' } | { state: 'invalid'; reason: string }

export interface DropFacts {
  drag: Pick<InternalDrag, 'node' | 'sourceDir' | 'entries'> | null
  target: DropTarget | null
  /** `writeBlockReason` for the target folder (null when writable). */
  targetBlock: string | null
  /** `entryBlockReason` of the first dragged item that can't be moved away (null when all can). */
  sourceBlock: string | null
  /** The copy modifier is held. */
  copy: boolean
}

/** What dropping the current drag on `target` would do. Pure, so it's easy to test. */
export function decideDrop({ drag, target, targetBlock, sourceBlock, copy }: DropFacts): DropDecision {
  if (!drag || !target) return { state: 'idle' }
  if (drag.node !== target.node) return { state: 'invalid', reason: 'Moving between nodes arrives in a later version.' }
  // Dropping where the items already are does nothing: no highlight.
  if (target.dir === drag.sourceDir) return { state: 'idle' }
  if (drag.entries.some((e) => e.kind === 'dir' && isInsideOrSame(target.dir, e.path))) {
    return { state: 'invalid', reason: "A folder can't go into itself." }
  }
  if (targetBlock) return { state: 'invalid', reason: targetBlock }
  if (!copy && sourceBlock) return { state: 'invalid', reason: sourceBlock }
  return { state: 'valid' }
}

/** Alt/Option copies on macOS, Ctrl copies elsewhere. */
export function isCopyModifier(e: { altKey: boolean; ctrlKey: boolean }, mac: boolean): boolean {
  return mac ? e.altKey : e.ctrlKey
}

function onMac(): boolean {
  return typeof navigator !== 'undefined' && /mac|iphone|ipad/i.test(navigator.platform || navigator.userAgent)
}

type View = { state: DropDecision['state']; reason: string | null }
const IDLE: View = { state: 'idle', reason: null }

/**
 * Makes an element a drop target for Keepnet items: same node moves (a modifier copies);
 * other nodes are refused with a reason until M5. `state` drives the highlight; `reason` is
 * shown as the title while an invalid drag hovers. Drags from the desktop are left alone for
 * the upload drop zone.
 */
export function useDropTarget(target: DropTarget | null): {
  handlers: DropTargetProps
  state: 'idle' | 'valid' | 'invalid'
  reason: string | null
} {
  const { nodes } = useNodes()
  const ops = useFileOps()
  const [view, setView] = useState<View>(IDLE)

  // A drag that ends somewhere else (Escape, dropped elsewhere) leaves no highlight behind.
  useEffect(() => {
    const reset = () => setView(IDLE)
    endListeners.add(reset)
    return () => {
      endListeners.delete(reset)
    }
  }, [])

  const show = (next: View) => setView((prev) => (prev.state === next.state && prev.reason === next.reason ? prev : next))

  const facts = (e: DragEvent): DropFacts => {
    const drag = currentDrag
    const targetNode = target ? nodes.find((n) => n.name === target.node) : undefined
    const sourceNode = drag ? nodes.find((n) => n.name === drag.node) : undefined
    let sourceBlock: string | null = null
    if (drag) {
      for (const entry of drag.entries) {
        sourceBlock = entryBlockReason(sourceNode, entry)
        if (sourceBlock) break
      }
    }
    return {
      drag,
      target,
      targetBlock: target ? writeBlockReason(targetNode, target.dir) : null,
      sourceBlock,
      copy: isCopyModifier(e, onMac()),
    }
  }

  const over = (e: DragEvent) => {
    if (!isInternalDrag(e.dataTransfer)) return
    const f = facts(e)
    const decision = decideDrop(f)
    if (decision.state === 'idle') {
      show(IDLE)
      return
    }
    // The innermost target that has an opinion wins; the folder view behind it stays quiet.
    e.stopPropagation()
    if (decision.state === 'valid') {
      e.preventDefault()
      e.dataTransfer.dropEffect = f.copy ? 'copy' : 'move'
      show({ state: 'valid', reason: null })
    } else {
      e.dataTransfer.dropEffect = 'none'
      show({ state: 'invalid', reason: decision.reason })
    }
  }

  const leave = (e: DragEvent) => {
    const into = e.relatedTarget
    if (into instanceof Node && e.currentTarget.contains(into)) return
    show(IDLE)
  }

  const drop = (e: DragEvent) => {
    if (!isInternalDrag(e.dataTransfer)) return
    const f = facts(e)
    const decision = decideDrop(f)
    show(IDLE)
    if (decision.state !== 'valid' || !f.drag || !target) return
    e.preventDefault()
    e.stopPropagation()
    void ops.transfer(f.copy ? 'copy' : 'move', f.drag.node, f.drag.entries, target.dir)
  }

  return { handlers: { onDragEnter: over, onDragOver: over, onDragLeave: leave, onDrop: drop }, state: view.state, reason: view.reason }
}
