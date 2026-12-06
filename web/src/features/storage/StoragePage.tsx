import { HardDrive } from 'lucide-react'
import { useDocumentTitle } from '../../ui/hooks'

/** Skeleton: replaced by the Storage builder. */
export default function StoragePage() {
  useDocumentTitle('Storage — Keepnet')
  return (
    <div className="page" data-testid="storage-page">
      <h1>
        <HardDrive size={22} aria-hidden="true" />
        Storage
      </h1>
    </div>
  )
}
