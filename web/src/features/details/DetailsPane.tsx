import type { FileEntry, NodeSummary } from '../../proto/generated'

export interface DetailsPaneProps {
  /** The machine the items are on. */
  node: NodeSummary
  /** Wire path of the folder on screen (what the pane describes when nothing is selected). */
  folder: string
  /** The selected entries: none (the folder itself), one, or several. */
  selection: readonly FileEntry[]
  /** Closes the pane (the pane's own X). */
  onClose: () => void
  /** `pane`: beside the folder view. `viewer`: inside the pop-over viewer, beside the content. */
  variant?: 'pane' | 'viewer'
}

/** STUB (the details builder replaces it; keep the exported names and props). */
export function DetailsPane({ selection, onClose }: DetailsPaneProps) {
  return (
    <aside className="details-pane" aria-label="Details" data-testid="details-pane">
      <p>{selection.length === 0 ? 'This folder' : selection.length === 1 ? selection[0]!.name : `${selection.length} items selected`}</p>
      <button type="button" onClick={onClose}>
        Close details
      </button>
    </aside>
  )
}
