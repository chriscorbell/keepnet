// STUB (owner: W1).
export interface UploadTarget {
  node: string
  dir: string
  /** Non-null: drops are refused with this reason. */
  disabledReason: string | null
}

/** Window-wide drop target for files and folders from the desktop. `null`: not on a folder. */
export function UploadDropZone({ target }: { target: UploadTarget | null }) {
  void target
  return null
}
