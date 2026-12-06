import type { FileEntry, NodeSummary } from '../../proto/generated'
import { DetailsPanel } from './DetailsPanel'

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
  /**
   * Changes whenever the folder's listing does (for example its entry count and newest mtime), so
   * the folder's own details are asked again after an upload or a delete.
   */
  revision?: string
}

/** The right-hand pane that is only about facts: what the selected item (or the folder) is, where, and what happened to it. */
export function DetailsPane({ node, folder, selection, onClose, variant = 'pane', revision }: DetailsPaneProps) {
  return (
    <aside className={`details-pane is-${variant}`} aria-label="Details" data-testid="details-pane">
      <DetailsPanel node={node} folder={folder} selection={selection} onClose={onClose} layout={variant} revision={revision} />
    </aside>
  )
}
