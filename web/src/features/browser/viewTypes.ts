import type { DragEvent, MouseEvent, Ref } from 'react'
import type { FileEntry } from '../../proto/generated'

export interface ViewHandle {
  scrollToIndex: (index: number) => void
}

export interface EntryViewProps {
  node: string
  entries: readonly FileEntry[]
  selected: ReadonlySet<string>
  /** The keyboard cursor (wire path). */
  focusPath: string | null
  /** The node is offline: downloads can't start. */
  disabled: boolean
  onEntryClick: (e: MouseEvent, entry: FileEntry) => void
  onEntryOpen: (entry: FileEntry) => void
  onEntryDragStart: (e: DragEvent, entry: FileEntry) => void
  ref?: Ref<ViewHandle>
}

export const OFFLINE_TITLE = 'This node is offline, so files can’t be downloaded right now'
