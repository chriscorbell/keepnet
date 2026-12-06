/**
 * Seam for M4 quick edits. The text viewer is read-only in M3: `EDITING_ENABLED` stays false
 * and nothing saves. M4 flips it (or removes it), adds a save bar that calls `onSave`, and
 * the viewer already feeds {@link canEdit} into a CodeMirror compartment.
 */
export const EDITING_ENABLED = false

export interface EditInputs {
  /** The caller passed `onSave`. */
  hasSave: boolean
  /** File size in bytes (the baseline the hub checks a save against). */
  size: number
  /** `capabilities.text_edit_max_bytes`. */
  maxBytes: number
  /** The whole file is loaded into the editor. */
  fullyLoaded: boolean
  /** The content was recognized as text. */
  isText: boolean
}

/** True when the editor may accept edits: saveable, small enough, fully loaded text. */
export function canEdit(i: EditInputs, enabled: boolean = EDITING_ENABLED): boolean {
  return enabled && i.hasSave && i.isText && i.fullyLoaded && i.size <= i.maxBytes
}
