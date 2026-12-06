import { joinPath, parentPath, pathSegments } from '../../app/paths'
import type { FileEntry, NodeSummary } from '../../proto/generated'
import { isInsideOrSame } from '../fileops/clipboard'
import { crossNodeBlockReason, entryBlockReason, transferBlockReason, writeBlockReason } from '../fileops/permissions'

export type PickerOp = 'copy' | 'move'

/** The sub-folders of a listing, by name (the picker only goes into folders). */
export function folderRows(entries: readonly FileEntry[]): FileEntry[] {
  return entries
    .filter((e) => e.kind === 'dir')
    .sort((a, b) => a.name.localeCompare(b.name, undefined, { numeric: true, sensitivity: 'base' }))
}

/** One step up, or null at the root. */
export function pickerParent(dir: string): string | null {
  return pathSegments(dir).length === 0 ? null : parentPath(dir)
}

/** `[label, path]` for each step from the node's root to `dir`, for the picker's path bar. */
export function pickerCrumbs(node: string, dir: string): Array<{ label: string; path: string }> {
  const out = [{ label: node, path: '/' }]
  let path = '/'
  for (const segment of pathSegments(dir)) {
    path = joinPath(path, segment)
    out.push({ label: segment, path })
  }
  return out
}

/**
 * Why a node can't be picked as the destination, or null: it's offline, its agent can't change
 * files, or (for another node than the source) an agent can't take part in a verified copy.
 */
export function nodeChoiceReason(source: NodeSummary | undefined, target: NodeSummary): string | null {
  if (!target.online) return 'offline'
  if (!target.writable) return "its agent can't change files"
  if (source && source.name !== target.name) {
    const reason = transferBlockReason(source, target)
    if (reason) return reason.includes('Update') ? "its agent can't copy between nodes" : 'unavailable'
  }
  return null
}

export interface PickerFacts {
  op: PickerOp
  source: NodeSummary | undefined
  sourceDir: string
  entries: readonly Pick<FileEntry, 'path' | 'name' | 'kind'>[]
  dest: NodeSummary | undefined
  destDir: string
}

/**
 * Why the entries can't go into `destDir` on the destination node, or null when they can. Same
 * rules as pasting: the destination takes writes, a move may change the source, a folder can't go
 * into itself, and a move into the folder they already sit in does nothing.
 */
export function pickerBlockReason(f: PickerFacts): string | null {
  const sameNode = f.source !== undefined && f.dest !== undefined && f.source.name === f.dest.name
  if (!sameNode) return crossNodeBlockReason(f.source, f.dest, f.destDir, f.entries, f.op)
  const write = writeBlockReason(f.dest, f.destDir)
  if (write) return write
  if (f.op === 'move') {
    for (const e of f.entries) {
      const blocked = entryBlockReason(f.source, e)
      if (blocked) return blocked
    }
  }
  if (f.entries.some((e) => e.kind === 'dir' && isInsideOrSame(f.destDir, e.path))) return "A folder can't be put inside itself."
  if (f.op === 'move' && f.destDir === f.sourceDir) return 'They are already in this folder.'
  return null
}
