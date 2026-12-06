import { ArrowRightLeft, Copy, Download, ListChecks, Trash2, X } from 'lucide-react'
import type { ReactNode } from 'react'

interface Props {
  count: number
  total: number
  /** Why each group of actions is off right now; null when it's on. Nothing selected turns them all off. */
  reasons: { download: string | null; copy: string | null; change: string | null }
  onSelectAll: () => void
  onDownload: () => void
  onCopyTo: () => void
  onMoveTo: () => void
  onTrash: () => void
  onCancel: () => void
}

function BarButton({ icon, label, reason, onClick }: { icon: ReactNode; label: string; reason: string | null; onClick: () => void }) {
  return (
    <button
      type="button"
      className={`bar-btn${reason ? ' is-disabled' : ''}`}
      aria-disabled={reason ? true : undefined}
      aria-label={label}
      aria-description={reason ?? undefined}
      title={reason ?? label}
      onClick={reason ? undefined : onClick}
    >
      {icon}
      <span>{label}</span>
    </button>
  )
}

/** The bar select mode shows at the bottom: how many are selected, and what to do with them. */
export function SelectionBar({ count, total, reasons, onSelectAll, onDownload, onCopyTo, onMoveTo, onTrash, onCancel }: Props) {
  const none = count === 0 ? 'Select something first.' : null
  return (
    <div className="selection-bar" role="toolbar" aria-label="Selection actions" data-testid="selection-bar">
      <div className="selection-top">
        <span className="selection-count" role="status" data-testid="selection-count">
          {count === 0 ? 'Nothing selected' : `${count} selected`}
        </span>
        <button type="button" className="bar-link" onClick={onSelectAll} disabled={count === total}>
          <ListChecks size={16} aria-hidden="true" />
          Select all
        </button>
        <button type="button" className="bar-link" onClick={onCancel}>
          <X size={16} aria-hidden="true" />
          Cancel
        </button>
      </div>
      <div className="selection-actions">
        <BarButton icon={<Download size={20} aria-hidden="true" />} label="Download" reason={none ?? reasons.download} onClick={onDownload} />
        <BarButton icon={<Copy size={20} aria-hidden="true" />} label="Copy to…" reason={none ?? reasons.copy} onClick={onCopyTo} />
        <BarButton icon={<ArrowRightLeft size={20} aria-hidden="true" />} label="Move to…" reason={none ?? reasons.change} onClick={onMoveTo} />
        <BarButton icon={<Trash2 size={20} aria-hidden="true" />} label="Move to trash" reason={none ?? reasons.change} onClick={onTrash} />
      </div>
    </div>
  )
}
