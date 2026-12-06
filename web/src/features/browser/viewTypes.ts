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
  /** The listing is cached (the node is offline): downloads and drag-out can't start. */
  disabled: boolean
  onEntryClick: (e: MouseEvent, entry: FileEntry) => void
  onEntryOpen: (entry: FileEntry) => void
  onEntryDragStart: (e: DragEvent, entry: FileEntry) => void
  ref?: Ref<ViewHandle>
}

/** Why actions that need the node are disabled while its cached index is shown. */
export const offlineTitle = (node: string) => `${node} is offline. Downloads need the node online.`
