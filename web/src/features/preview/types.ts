import type { FileEntry, PreviewCapabilities, PreviewInfo } from '../../proto/generated'

/**
 * Props every quick-look viewer gets. Heavy viewers (PDF, text, Markdown) are separate
 * modules whose default export takes these props; quick look loads them with
 * `React.lazy` the first time one is needed.
 */
export interface ViewerProps {
  node: string
  entry: FileEntry
  info: PreviewInfo
  capabilities: PreviewCapabilities
  /**
   * URL of the bytes to show: the raw file for most kinds, the converted WebP for
   * `converted_image`, the converted PDF for `office`.
   */
  src: string
  /**
   * Set when the file can be saved (the node is online, the path isn't read-only, the agent
   * can write). The text viewer then offers editing for files up to
   * `capabilities.text_edit_max_bytes` and calls this to save. `baseline` is the size and mtime
   * the viewer last read or saved, so the hub can refuse a save if the file changed on disk
   * (a `stale` error); `force` skips that check. Resolves to the file as it is now, which
   * becomes the next baseline.
   */
  onSave?: (text: string, baseline: SaveBaseline, opts?: { force?: boolean }) => Promise<SaveBaseline>
  /** Why `onSave` isn't set, as a short phrase ("this node is offline"). */
  readOnlyReason?: string | null
  /**
   * Saving is impossible right now (the node went offline while the user was typing). The editor
   * keeps its text and stays editable; Save is disabled and shows this plain sentence.
   */
  saveBlockedReason?: string | null
  /**
   * Put the caret in the editor as soon as it is ready (a file that was just created, so the
   * person can type at once). Markdown opens on its source for the same reason.
   */
  autoFocusEditor?: boolean
  /** Called with true while the viewer holds edits that aren't saved, and false otherwise. */
  onDirtyChange?: (dirty: boolean) => void
}

export interface SaveBaseline {
  size: number
  mtime_ms?: number
}
