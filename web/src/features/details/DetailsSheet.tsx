import type { FileEntry, NodeSummary } from '../../proto/generated'

export interface DetailsSheetProps {
  node: NodeSummary
  /** The item the phone's actions menu was opened on. */
  entry: FileEntry
  onClose: () => void
}

/** STUB (the details builder replaces it; keep the exported names and props). A phone bottom sheet. */
export function DetailsSheet({ entry, onClose }: DetailsSheetProps) {
  return (
    <div role="dialog" aria-modal="true" aria-label={`Details of ${entry.name}`} data-testid="details-sheet">
      <p>{entry.name}</p>
      <button type="button" onClick={onClose}>
        Close
      </button>
    </div>
  )
}
