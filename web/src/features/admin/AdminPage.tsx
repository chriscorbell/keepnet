import { useDocumentTitle } from '../../ui/hooks'
import { IndexingSection } from '../indexing/IndexingSection'
import { AuditTable } from './AuditTable'
import { JoinTokenPanel } from './JoinTokenPanel'
import { NodeTable } from './NodeTable'
import './admin.css'

export default function AdminPage() {
  useDocumentTitle('Admin — Keepnet')
  return (
    <div className="page admin-page">
      <h1>Admin</h1>
      <JoinTokenPanel />
      <NodeTable />
      <IndexingSection />
      <AuditTable />
    </div>
  )
}
