import { useEffect, useRef } from 'react'
import { createPortal } from 'react-dom'
import type { FileEntry, NodeSummary } from '../../proto/generated'
import { DetailsPanel } from './DetailsPanel'

export interface DetailsSheetProps {
  node: NodeSummary
  /** The item the phone's actions menu was opened on. */
  entry: FileEntry
  onClose: () => void
}

const FOCUSABLE = 'a[href], button:not([disabled]), input:not([disabled]), select, textarea, [tabindex]:not([tabindex="-1"])'

/**
 * A phone's bottom sheet with one item's details. Focus moves in and comes back, Tab stays
 * inside, Escape and a tap on the backdrop close it.
 */
export function DetailsSheet({ node, entry, onClose }: DetailsSheetProps) {
  const ref = useRef<HTMLDivElement>(null)
  const selection = [entry]

  useEffect(() => {
    const previous = document.activeElement as HTMLElement | null
    ref.current?.focus()
    return () => previous?.focus?.()
  }, [])

  const onKeyDown = (e: React.KeyboardEvent) => {
    if (e.key === 'Escape') {
      e.stopPropagation()
      onClose()
      return
    }
    if (e.key !== 'Tab' || !ref.current) return
    const items = [...ref.current.querySelectorAll<HTMLElement>(FOCUSABLE)]
    const first = items[0]
    const last = items[items.length - 1]
    if (!first || !last) return
    const inside = ref.current.contains(document.activeElement)
    if (e.shiftKey && (document.activeElement === first || !inside || document.activeElement === ref.current)) {
      e.preventDefault()
      last.focus()
    } else if (!e.shiftKey && (document.activeElement === last || !inside)) {
      e.preventDefault()
      first.focus()
    }
  }

  return createPortal(
    <div className="details-sheet-backdrop" data-testid="details-sheet-backdrop" onMouseDown={(e) => e.target === e.currentTarget && onClose()}>
      <div
        ref={ref}
        className="details-sheet"
        role="dialog"
        aria-modal="true"
        aria-label={`Details of ${entry.name}`}
        tabIndex={-1}
        data-testid="details-sheet"
        onKeyDown={onKeyDown}
      >
        <DetailsPanel node={node} folder={entry.path} selection={selection} onClose={onClose} layout="sheet" />
      </div>
    </div>,
    document.body,
  )
}
