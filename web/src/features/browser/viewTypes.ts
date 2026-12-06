import type { DragEvent, MouseEvent, Ref } from 'react'
import type { FileEntry } from '../../proto/generated'

export interface ViewHandle {
  scrollToIndex: (index: number) => void
}

/** The entry being renamed inline, and why the last attempt was refused. */
export interface RenameState {
  path: string
  error: string | null
}

export interface EntryViewProps {
  node: string
  entries: readonly FileEntry[]
  selected: ReadonlySet<string>
  /** The keyboard cursor (wire path). */
  focusPath: string | null
  /** The listing is cached (the node is offline): downloads and drag-out can't start. */
  disabled: boolean
  onEntryClick: (e: MouseEvent, entry: FileEntry) => void
  onEntryOpen: (entry: FileEntry) => void
  onEntryDragStart: (e: DragEvent, entry: FileEntry) => void
  onEntryDragEnd?: () => void
  /** Inline rename in progress, if any. */
  rename?: RenameState | null
  /** Resolves true when the rename went through, false when it was refused (`rename.error` says why). */
  onRenameCommit?: (entry: FileEntry, name: string) => Promise<boolean>
  onRenameCancel?: () => void
  ref?: Ref<ViewHandle>
}

/** Why actions that need the node are disabled while its cached index is shown. */
export const offlineTitle = (node: string) => `${node} is offline. Downloads need the node online.`

/** What an entry's name cell needs to show an inline rename field. */
export interface EntryRename {
  error: string | null
  onCommit: (name: string) => Promise<boolean>
  onCancel: () => void
}

export const noop = (): void => undefined
export const refuseRename = (): Promise<boolean> => Promise.resolve(false)
