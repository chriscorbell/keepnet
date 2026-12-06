/** Contract for name conflicts (uploads, copies, moves). Owner of the dialog: features/fileops. */
import type { ConflictMode, EntryKind, FileEntry } from '../../proto/generated'

/** What the user can pick. */
export type ConflictChoiceMode = Exclude<ConflictMode, 'ask'>

export interface ConflictInfo {
  operation: 'upload' | 'copy' | 'move'
  node: string
  destDir: string
  /** The name in the way. */
  name: string
  existing: FileEntry
  incoming: { name: string; kind: EntryKind; size?: number; mtime_ms?: number; node?: string }
  /** Conflicts still to come in this batch after this one, when known (for "apply to all"). */
  remaining: number
}

export type ConflictChoice = { mode: ConflictChoiceMode; applyToAll: boolean } | { mode: 'cancel' }

/** Shows the conflict dialog and resolves with the user's choice. */
export type ConflictResolver = (info: ConflictInfo) => Promise<ConflictChoice>
