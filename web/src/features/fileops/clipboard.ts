// STUB (owner: W2a).
import type { FileEntry } from '../../proto/generated'

export interface ClipboardState {
  mode: 'copy' | 'cut'
  node: string
  sourceDir: string
  items: readonly FileEntry[]
}

export type PasteDecision = { ok: true; op: 'copy' | 'move' } | { ok: false; reason: string }

/** Whether the clipboard can be pasted into `target`, and as what. Cross-node pastes arrive in a later version. */
export function pasteDecision(clip: ClipboardState | null, target: { node: string; dir: string }): PasteDecision {
  void target
  return clip ? { ok: true, op: clip.mode === 'cut' ? 'move' : 'copy' } : { ok: false, reason: 'Nothing to paste.' }
}

export interface Clipboard {
  clip: ClipboardState | null
  copy(node: string, sourceDir: string, items: readonly FileEntry[]): void
  cut(node: string, sourceDir: string, items: readonly FileEntry[]): void
  clear(): void
}

/** The app-wide Keepnet clipboard (not the system clipboard). */
export function useClipboard(): Clipboard {
  return { clip: null, copy: () => undefined, cut: () => undefined, clear: () => undefined }
}
