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
  /** Every byte decoded as valid UTF-8 (saving would otherwise change the file). Default true. */
  validUtf8?: boolean
}

/** True when the editor may accept edits: saveable, small enough, fully loaded UTF-8 text. */
export function canEdit(i: EditInputs): boolean {
  return i.hasSave && i.isText && i.fullyLoaded && i.size <= i.maxBytes && i.validUtf8 !== false
}

/** Why a file that could be edited isn't, as a short phrase for the info bar, or null. */
export function readOnlyNote(i: EditInputs, formatLimit: (bytes: number) => string, reason: string | null | undefined): string | null {
  if (i.size > i.maxBytes) return `Read-only: over ${formatLimit(i.maxBytes)}`
  if (!i.hasSave) return reason ? `Read-only: ${reason}` : null
  if (i.validUtf8 === false) return 'Read-only: not valid UTF-8, so saving would change it'
  if (!i.fullyLoaded && i.isText) return 'Load the whole file to edit it'
  return null
}
