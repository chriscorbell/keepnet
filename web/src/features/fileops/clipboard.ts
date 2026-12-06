import { useMemo, useSyncExternalStore } from 'react'
import type { FileEntry, NodeSummary } from '../../proto/generated'
import { crossNodeBlockReason } from './permissions'

export interface ClipboardState {
  mode: 'copy' | 'cut'
  node: string
  sourceDir: string
  items: readonly FileEntry[]
}

export type PasteDecision = { ok: true; op: 'copy' | 'move' } | { ok: false; reason: string }

/** Whether `dir` is `folder` or inside it (wire paths, whole segments). */
export function isInsideOrSame(dir: string, folder: string): boolean {
  const base = folder.replace(/\/+$/, '')
  return dir === folder || dir === base || dir.startsWith(`${base}/`)
}

/**
 * Whether the clipboard can be pasted into `target`, and as what. Within a node a copy copies
 * and a cut moves; across nodes (`nodes` says what each can do) a copy is a verified copy and a
 * cut a verified move, both run by the hub.
 */
export function pasteDecision(
  clip: ClipboardState | null,
  target: { node: string; dir: string },
  nodes: readonly NodeSummary[],
): PasteDecision {
  if (!clip || clip.items.length === 0) return { ok: false, reason: 'Nothing to paste.' }
  const op = clip.mode === 'cut' ? 'move' : 'copy'
  if (clip.node !== target.node) {
    const reason = crossNodeBlockReason(
      nodes.find((n) => n.name === clip.node),
      nodes.find((n) => n.name === target.node),
      target.dir,
      clip.items,
      op,
    )
    return reason ? { ok: false, reason } : { ok: true, op }
  }
  if (clip.items.some((e) => e.kind === 'dir' && isInsideOrSame(target.dir, e.path))) {
    return { ok: false, reason: "A folder can't be pasted into itself." }
  }
  if (clip.mode === 'cut' && target.dir === clip.sourceDir) return { ok: false, reason: "They're already in this folder." }
  return { ok: true, op }
}

export interface Clipboard {
  clip: ClipboardState | null
  copy(node: string, sourceDir: string, items: readonly FileEntry[]): void
  cut(node: string, sourceDir: string, items: readonly FileEntry[]): void
  clear(): void
}

// One clipboard for the whole app: it survives navigating between folders.
let current: ClipboardState | null = null
const listeners = new Set<() => void>()

function set(next: ClipboardState | null): void {
  current = next
  for (const l of [...listeners]) l()
}

const subscribe = (l: () => void) => {
  listeners.add(l)
  return () => {
    listeners.delete(l)
  }
}

/** The clipboard right now (for code that isn't a component). */
export function getClipboard(): ClipboardState | null {
  return current
}

export function copyToClipboard(node: string, sourceDir: string, items: readonly FileEntry[]): void {
  set(items.length === 0 ? null : { mode: 'copy', node, sourceDir, items: [...items] })
}

export function cutToClipboard(node: string, sourceDir: string, items: readonly FileEntry[]): void {
  set(items.length === 0 ? null : { mode: 'cut', node, sourceDir, items: [...items] })
}

export function clearClipboard(): void {
  if (current) set(null)
}

/** The app-wide Keepnet clipboard (not the system clipboard). */
export function useClipboard(): Clipboard {
  const clip = useSyncExternalStore(subscribe, getClipboard, getClipboard)
  return useMemo(() => ({ clip, copy: copyToClipboard, cut: cutToClipboard, clear: clearClipboard }), [clip])
}
