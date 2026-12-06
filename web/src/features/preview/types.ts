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
   * Quick edits arrive in M4. When set, the text viewer may offer editing for files up to
   * `capabilities.text_edit_max_bytes` and calls this to save. `baseline` is the size and
   * mtime the viewer loaded, so the hub can refuse a save if the file changed on disk.
   * Not passed in M3: every viewer is read-only.
   */
  onSave?: (text: string, baseline: { size: number; mtime_ms?: number }) => Promise<void>
}
