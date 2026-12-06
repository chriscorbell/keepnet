import { Check, MoreVertical } from 'lucide-react'
import type { FileEntry } from '../../proto/generated'

/**
 * The button on every row and tile that opens the entry's actions menu: the touch way to reach
 * what a mouse does with a right-click and the keyboard with shortcuts. It is always there on a
 * phone or touch screen and shows on hover or selection with a mouse.
 */
export function ActionsButton({
  entry,
  open,
  onMenu,
}: {
  entry: FileEntry
  open: boolean
  onMenu: (entry: FileEntry, trigger: HTMLElement) => void
}) {
  return (
    <button
      type="button"
      className="entry-actions-btn"
      aria-label={`Actions for ${entry.name}`}
      aria-haspopup="menu"
      aria-expanded={open}
      // The list is one tab stop; its keys (F2, Delete, Space...) cover the keyboard.
      tabIndex={-1}
      draggable={false}
      onClick={(e) => {
        e.stopPropagation()
        onMenu(entry, e.currentTarget)
      }}
      onDoubleClick={(e) => e.stopPropagation()}
    >
      <MoreVertical size={18} aria-hidden="true" />
    </button>
  )
}

/** The checkbox select mode shows on a row or tile. The row's `aria-selected` is what assistive tech reads. */
export function SelectCheck({ selected }: { selected: boolean }) {
  return (
    <span className={`select-check${selected ? ' is-checked' : ''}`} aria-hidden="true" data-testid="select-check">
      {selected && <Check size={14} strokeWidth={3} />}
    </span>
  )
}
