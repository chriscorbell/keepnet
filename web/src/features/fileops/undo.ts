/**
 * The pure parts of "Undo": what the toast says, what can be undone, and the reverse operation.
 * `useFileOps` runs the operations; nothing here touches the network.
 */
import { joinPath, parentPath } from '../../app/paths'
import type { FileEntry, ItemResult, TrashItem } from '../../proto/generated'

/** How long an undo toast stays (it pauses while hovered or focused). */
export const UNDO_NOTICE_MS = 8000

export const quote = (name: string) => `“${name}”`

/** "“a.txt”" for one item, "3 items" for several. */
export function namesLabel(names: readonly string[]): string {
  return names.length === 1 ? quote(names[0]!) : `${names.length} items`
}

/** "Moved “a.txt” to the trash", plus ", and deleted one item permanently" when something was deleted for good. */
export function trashedMessage(trashedNames: readonly string[], deletedCount: number): string {
  const moved = trashedNames.length > 0 ? `Moved ${namesLabel(trashedNames)} to the trash` : ''
  if (deletedCount === 0) return moved
  const deleted = `${deletedCount === 1 ? 'one item' : `${deletedCount} items`} permanently`
  return moved ? `${moved}, and deleted ${deleted}` : `Deleted ${deleted}`
}

export interface TrashUndo {
  /** The trash ids to restore. */
  ids: string[]
  /** Each id's item, for naming what came back. */
  items: Map<string, TrashItem>
}

/**
 * What a trash request can take back: the items that went to the trash and say where (`trash_item`).
 * Null when nothing can be restored, such as when everything was deleted permanently.
 */
export function trashUndoOf(results: readonly ItemResult[]): TrashUndo | null {
  const items = new Map<string, TrashItem>()
  for (const r of results) if (r.status === 'done' && r.trash_item) items.set(r.trash_item.id, r.trash_item)
  return items.size > 0 ? { ids: [...items.keys()], items } : null
}

export const movedMessage = (names: readonly string[], destName: string) => `Moved ${namesLabel(names)} to ${destName}`
export const copiedMessage = (names: readonly string[], destName: string) => `Copied ${namesLabel(names)} to ${destName}`

export interface MoveBack {
  /** The folder the items came from. */
  dir: string
  /** The items where they are now. */
  entries: FileEntry[]
}

/**
 * The reverse of a move: the items that actually moved (`done`), at the place they landed
 * (`result.entry`, which carries a number when the name was kept both ways), grouped by the folder
 * they came from, in the order they were moved.
 */
export function planMoveBack(done: ReadonlyArray<{ item: FileEntry; result: ItemResult }>, destDir: string): MoveBack[] {
  const groups = new Map<string, FileEntry[]>()
  for (const { item, result } of done) {
    const dir = parentPath(item.path)
    // A node that doesn't report the moved entry still tells where it went: under the same name.
    const now = result.entry ?? { ...item, path: joinPath(destDir, item.name) }
    groups.set(dir, [...(groups.get(dir) ?? []), now])
  }
  return [...groups].map(([dir, entries]) => ({ dir, entries }))
}

export const movedBackMessage = (names: readonly string[]) => `Moved ${namesLabel(names)} back`

/** A rename is only worth an undo when the name really changed. */
export const canUndoRename = (oldName: string, newName: string) => oldName !== newName

export const renamedMessage = (newName: string) => `Renamed to ${quote(newName)}`
export const renamedBackMessage = (name: string) => `Renamed back to ${quote(name)}`
export const renameUndoTakenMessage = (name: string) => `Couldn't undo: ${quote(name)} is taken now`

/** "Restored “a.txt”", "Restored 3 items", or "Restored “a.txt” as “a (2).txt”" when the original name was taken. */
export function restoredMessage(restored: ReadonlyArray<{ from: string; to: string }>): string {
  if (restored.length === 1) {
    const { from, to } = restored[0]!
    return from === to ? `Restored ${quote(from)}` : `Restored ${quote(from)} as ${quote(to)}`
  }
  return `Restored ${restored.length} items`
}
