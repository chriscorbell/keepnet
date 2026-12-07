import { useEffect, useRef, useState, useSyncExternalStore, type DragEvent } from 'react'
import { baseName } from '../../app/paths'
import type { FileEntry } from '../../proto/generated'
import { useNodes } from '../nodes/nodes'
import { useTransfers } from '../transfers/TransferProvider'
import { uploadDropped } from '../upload/dropFiles'
import { isInsideOrSame } from './clipboard'
import { hideDropChip, resetDropChip, showDropChip } from './dropChip'
import { useConflictResolver, useNotices } from './FileOpsProvider'
import { entryBlockReason, transferBlockReason, writeBlockReason } from './permissions'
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
  resetDropChip()
  for (const l of [...endListeners]) l()
}

/** True while the drag carries Keepnet items (not files from the desktop). */
export function isInternalDrag(dt: DataTransfer | null): boolean {
  return dt?.types.includes(INTERNAL_DRAG_MIME) ?? false
}

/** True while the drag carries files from outside the page (the desktop), not Keepnet's own items or selected text. */
export function isFileDrag(dt: DataTransfer | null): boolean {
  return !!dt && Array.from(dt.types ?? []).includes('Files') && !isInternalDrag(dt)
}

// Drop targets under a desktop file drag publish here, so the page-wide upload overlay can step aside:
// the highlighted target and its chip say where the files go.
const hoveredByFileDrag = new Set<object>()
const fileHoverListeners = new Set<() => void>()
function notifyFileHover(): void {
  for (const l of [...fileHoverListeners]) l()
}
/** A drop target reports (or withdraws) that a desktop file drag hovers it. */
export function setFileHover(by: object, on: boolean): void {
  if (hoveredByFileDrag.has(by) === on) return
  if (on) hoveredByFileDrag.add(by)
  else hoveredByFileDrag.delete(by)
  notifyFileHover()
}
/**
 * Forgets every hovered target (the desktop drag ended, was cancelled, or left the window): the
 * set the page-wide overlay reads, and what each target itself shows (highlight and chip), for
 * browsers that don't fire a `dragleave` on the target when a drag is cancelled.
 */
export function resetFileHover(): void {
  const hovered = hoveredByFileDrag.size > 0
  hoveredByFileDrag.clear()
  if (hovered) {
    resetDropChip()
    for (const l of [...endListeners]) l()
    notifyFileHover()
  }
}

/**
 * How deep a drag is inside an element, counting enters and leaves of the element and its
 * descendants. Moving between two children fires "enter" on the new one before "leave" on the old
 * one, so the count never touches 0 while the pointer stays inside. A leave whose `relatedTarget`
 * is known to be outside the element ends it outright (so a missed leave can't leave it stuck);
 * one with a null `relatedTarget` (some browsers) is left to the count.
 */
export function nextDragDepth(depth: number, event: 'enter' | 'over' | 'leave', into: 'inside' | 'outside' | 'unknown' = 'unknown'): number {
  if (event === 'enter') return depth + 1
  // A dragover with no enter before it (the count was reset) means the pointer is inside.
  if (event === 'over') return Math.max(depth, 1)
  if (into === 'outside') return 0
  return Math.max(0, depth - 1)
}
/** True while a desktop file drag hovers a specific drop target (a folder, a place, a machine). */
export function useFileDragOnTarget(): boolean {
  return useSyncExternalStore(
    (l) => {
      fileHoverListeners.add(l)
      return () => {
        fileHoverListeners.delete(l)
      }
    },
    () => hoveredByFileDrag.size > 0,
    () => false,
  )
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

export type DropDecision =
  | { state: 'idle' }
  /** `label` and `hint` feed the chip next to the pointer ("Copy to node-b", "Hold ⌘ to move"). */
  | { state: 'valid'; op: 'copy' | 'move'; label: string; hint: string | null }
  | { state: 'invalid'; reason: string }

export interface DropFacts {
  drag: Pick<InternalDrag, 'node' | 'sourceDir' | 'entries'> | null
  target: DropTarget | null
  /** `transferBlockReason` of the two nodes: offline, or an agent that can't copy between nodes (only matters across nodes). */
  transferBlock: string | null
  /** `writeBlockReason` for the target folder (null when writable). */
  targetBlock: string | null
  /** `entryBlockReason` of the first dragged item that can't be moved away (null when all can). */
  sourceBlock: string | null
  /** The copy modifier (Option on macOS, Ctrl elsewhere) is held. Within a node it turns the move into a copy. */
  copy: boolean
  /** The move modifier (Cmd on macOS, Shift elsewhere) is held. Across nodes it turns the copy into a move. */
  move: boolean
  mac: boolean
}

/** What dropping the current drag on `target` would do. Pure, so it's easy to test. */
export function decideDrop({ drag, target, transferBlock, targetBlock, sourceBlock, copy, move, mac }: DropFacts): DropDecision {
  if (!drag || !target) return { state: 'idle' }
  if (drag.node !== target.node) {
    // Across nodes the hub copies (verified) and a modifier makes it a move.
    if (transferBlock) return { state: 'invalid', reason: transferBlock }
    if (targetBlock) return { state: 'invalid', reason: targetBlock }
    if (move && sourceBlock) return { state: 'invalid', reason: sourceBlock }
    return {
      state: 'valid',
      op: move ? 'move' : 'copy',
      label: `${move ? 'Move' : 'Copy'} to ${target.node}`,
      hint: move ? null : `Hold ${moveKeyName(mac)} to move`,
    }
  }
  // Dropping where the items already are does nothing: no highlight.
  if (target.dir === drag.sourceDir) return { state: 'idle' }
  if (drag.entries.some((e) => e.kind === 'dir' && isInsideOrSame(target.dir, e.path))) {
    return { state: 'invalid', reason: "A folder can't go into itself." }
  }
  if (targetBlock) return { state: 'invalid', reason: targetBlock }
  if (!copy && sourceBlock) return { state: 'invalid', reason: sourceBlock }
  const where = baseName(target.dir) || target.node
  return {
    state: 'valid',
    op: copy ? 'copy' : 'move',
    label: `${copy ? 'Copy' : 'Move'} to ${where}`,
    hint: copy ? null : `Hold ${copyKeyName(mac)} to copy`,
  }
}

/**
 * What dropping files from the desktop on `target` would do: upload into that folder, or why it
 * can't (offline, read-only). Pure, like `decideDrop`.
 */
export function decideFileDrop({ target, targetBlock }: { target: DropTarget | null; targetBlock: string | null }): DropDecision {
  if (!target) return { state: 'idle' }
  if (targetBlock) return { state: 'invalid', reason: targetBlock }
  return { state: 'valid', op: 'copy', label: `Upload to ${baseName(target.dir) || target.node}`, hint: null }
}

/** Alt/Option copies on macOS, Ctrl copies elsewhere. */
export function isCopyModifier(e: { altKey: boolean; ctrlKey: boolean }, mac: boolean): boolean {
  return mac ? e.altKey : e.ctrlKey
}

/** Cmd moves on macOS, Shift moves elsewhere (a drag between nodes copies unless this is held). */
export function isMoveModifier(e: { metaKey: boolean; shiftKey: boolean }, mac: boolean): boolean {
  return mac ? e.metaKey : e.shiftKey
}

const copyKeyName = (mac: boolean) => (mac ? '⌥' : 'Ctrl')
const moveKeyName = (mac: boolean) => (mac ? '⌘' : 'Shift')

function onMac(): boolean {
  return typeof navigator !== 'undefined' && /mac|iphone|ipad/i.test(navigator.platform || navigator.userAgent)
}

type View = { state: DropDecision['state']; reason: string | null }
const IDLE: View = { state: 'idle', reason: null }

/**
 * Makes an element a drop target for Keepnet items: within a node a drop moves (a modifier
 * copies); onto another node it copies, verified, through the hub (a modifier moves). While a
 * drag hovers, a chip next to the pointer says what the drop would do or why it can't. `state`
 * drives the highlight; `reason` is shown as the title while an invalid drag hovers. Files dragged
 * in from the desktop work the same way: the folder takes them as an upload ("Upload to docs"),
 * ahead of the page-wide upload zone, which only takes what no target does.
 */
export function useDropTarget(target: DropTarget | null): {
  handlers: DropTargetProps
  state: 'idle' | 'valid' | 'invalid'
  reason: string | null
} {
  const { nodes } = useNodes()
  const ops = useFileOps()
  const { store } = useTransfers()
  const resolveConflict = useConflictResolver()
  const notices = useNotices()
  const [view, setView] = useState<View>(IDLE)
  const chipOwner = useRef({})
  const depth = useRef(0)

  // A drag that ends somewhere else (Escape, dropped elsewhere) leaves no highlight behind.
  useEffect(() => {
    const reset = () => {
      depth.current = 0
      setView(IDLE)
    }
    const by = chipOwner.current
    endListeners.add(reset)
    return () => {
      endListeners.delete(reset)
      hideDropChip(by)
      setFileHover(by, false)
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
    const mac = onMac()
    return {
      drag,
      target,
      transferBlock: drag && target && drag.node !== target.node ? transferBlockReason(sourceNode, targetNode) : null,
      targetBlock: target ? writeBlockReason(targetNode, target.dir) : null,
      sourceBlock,
      copy: isCopyModifier(e, mac),
      move: isMoveModifier(e, mac),
      mac,
    }
  }

  const fileDecision = (): DropDecision => {
    const targetNode = target ? nodes.find((n) => n.name === target.node) : undefined
    return decideFileDrop({ target, targetBlock: target ? writeBlockReason(targetNode, target.dir) : null })
  }

  const over = (e: DragEvent) => {
    const files = isFileDrag(e.dataTransfer)
    if (!files && !isInternalDrag(e.dataTransfer)) return
    depth.current = nextDragDepth(depth.current, e.type === 'dragenter' ? 'enter' : 'over')
    const decision = files ? fileDecision() : decideDrop(facts(e))
    if (decision.state === 'idle') {
      show(IDLE)
      hideDropChip(chipOwner.current)
      setFileHover(chipOwner.current, false)
      return
    }
    // The innermost target that has an opinion wins; the folder view behind it stays quiet. A file
    // drag keeps entering and leaving events flowing to the upload zone (it counts them), but its
    // dragover stops here: the target decides the cursor.
    if (!files || e.type === 'dragover') e.stopPropagation()
    if (files) setFileHover(chipOwner.current, true)
    const at = { x: e.clientX, y: e.clientY }
    if (decision.state === 'valid') {
      e.preventDefault()
      e.dataTransfer.dropEffect = decision.op
      show({ state: 'valid', reason: null })
      showDropChip(chipOwner.current, { ...at, kind: 'valid', text: decision.label, hint: decision.hint })
    } else {
      // A refused file drag still cancels the event, or the browser would open the file.
      if (files) e.preventDefault()
      e.dataTransfer.dropEffect = 'none'
      show({ state: 'invalid', reason: decision.reason })
      showDropChip(chipOwner.current, { ...at, kind: 'invalid', text: decision.reason, hint: null })
    }
  }

  const leave = (e: DragEvent) => {
    if (!isFileDrag(e.dataTransfer) && !isInternalDrag(e.dataTransfer)) return
    // The count, not `relatedTarget`: some browsers leave it null on every leave, which would clear
    // the highlight each time the pointer crosses from one child of the row to another.
    const into = e.relatedTarget
    const where = into instanceof Node ? (e.currentTarget.contains(into) ? 'inside' : 'outside') : 'unknown'
    depth.current = nextDragDepth(depth.current, 'leave', where)
    if (depth.current > 0) return
    show(IDLE)
    hideDropChip(chipOwner.current)
    setFileHover(chipOwner.current, false)
  }

  const drop = (e: DragEvent) => {
    depth.current = 0
    if (isFileDrag(e.dataTransfer)) {
      const decision = fileDecision()
      show(IDLE)
      hideDropChip(chipOwner.current)
      setFileHover(chipOwner.current, false)
      if (decision.state === 'idle' || !target) return
      // Never let the browser open the file; the page-wide zone doesn't get this drop.
      e.preventDefault()
      e.stopPropagation()
      if (decision.state === 'valid') uploadDropped(e.dataTransfer, target, { store, resolveConflict, notices })
      return
    }
    if (!isInternalDrag(e.dataTransfer)) return
    const decision = decideDrop(facts(e))
    show(IDLE)
    hideDropChip(chipOwner.current)
    const drag = currentDrag
    if (decision.state !== 'valid' || !drag || !target) return
    e.preventDefault()
    e.stopPropagation()
    void ops.transfer(decision.op, drag.node, drag.entries, target.dir, target.node)
  }

  return { handlers: { onDragEnter: over, onDragOver: over, onDragLeave: leave, onDrop: drop }, state: view.state, reason: view.reason }
}
