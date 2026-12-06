import { Ban, Check, Pencil, RotateCw, Trash2, X } from 'lucide-react'
import { useState, type FormEvent } from 'react'
import { describeError } from '../../api/client'
import * as api from '../../api/endpoints'
import { formatDate, formatRelative } from '../../app/format'
import type { JoinTokenResponse, NodeSummary } from '../../proto/generated'
import { Button } from '../../ui/Button'
import { Dialog } from '../../ui/Dialog'
import { useNow } from '../../ui/hooks'
import { useNodes } from '../nodes/nodes'
import { JoinCommand } from './JoinTokenPanel'
import { validateNodeName } from './nodeName'

function RenameCell({ node, onDone }: { node: NodeSummary; onDone: () => void }) {
  const { refresh } = useNodes()
  const [name, setName] = useState(node.name)
  const [error, setError] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)

  const submit = async (e: FormEvent) => {
    e.preventDefault()
    const next = name.trim()
    if (next === node.name) return onDone()
    const problem = validateNodeName(next)
    if (problem) return setError(problem)
    setBusy(true)
    try {
      await api.renameNode(node.id, next)
      refresh()
      onDone()
    } catch (err) {
      setError(describeError(err))
      setBusy(false)
    }
  }

  return (
    <form className="rename-form" onSubmit={submit} onKeyDown={(e) => e.key === 'Escape' && onDone()}>
      <input
        aria-label={`New name for ${node.name}`}
        value={name}
        autoFocus
        spellCheck={false}
        onChange={(e) => setName(e.target.value)}
      />
      <Button type="submit" size="sm" aria-label="Save name" disabled={busy}>
        <Check size={14} aria-hidden="true" />
      </Button>
      <Button size="sm" variant="ghost" aria-label="Cancel rename" onClick={onDone}>
        <X size={14} aria-hidden="true" />
      </Button>
      {error && (
        <span className="form-error" role="alert">
          {error}
        </span>
      )}
    </form>
  )
}

type Pending = { kind: 'revoke' | 'delete'; node: NodeSummary } | { kind: 'reenroll'; node: NodeSummary; token: JoinTokenResponse }

export function NodeTable() {
  const { nodes, status, refresh } = useNodes()
  const now = useNow()
  const [renaming, setRenaming] = useState<string | null>(null)
  const [pending, setPending] = useState<Pending | null>(null)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)

  const run = async (action: () => Promise<void>) => {
    setBusy(true)
    setError(null)
    try {
      await action()
      refresh()
    } catch (err) {
      setError(describeError(err))
    } finally {
      setBusy(false)
    }
  }

  const reenroll = (node: NodeSummary) =>
    run(async () => {
      const token = await api.createJoinToken({ reenroll_node_id: node.id })
      setPending({ kind: 'reenroll', node, token })
    })

  const confirm = () => {
    if (!pending || pending.kind === 'reenroll') return
    const { kind, node } = pending
    void run(async () => {
      if (kind === 'revoke') await api.revokeNode(node.id)
      else await api.deleteNode(node.id)
      setPending(null)
    })
  }

  return (
    <section className="admin-section" aria-labelledby="nodes-heading">
      <h2 id="nodes-heading">Nodes</h2>
      {error && (
        <p className="form-error" role="alert">
          {error}
        </p>
      )}
      {status === 'ready' && nodes.length === 0 ? (
        <p className="muted">No nodes yet. Add one above.</p>
      ) : (
        <div className="table-wrap">
          <table className="data-table" data-testid="admin-nodes">
            <thead>
              <tr>
                <th>Name</th>
                <th>Status</th>
                <th>OS / arch</th>
                <th>Agent</th>
                <th>Last seen</th>
                <th>Enrolled</th>
                <th>
                  <span className="visually-hidden">Actions</span>
                </th>
              </tr>
            </thead>
            <tbody>
              {nodes.map((n) => (
                <tr key={n.id} data-testid="admin-node-row" data-node={n.name}>
                  <td className="cell-name" data-label="Name">{renaming === n.id ? <RenameCell node={n} onDone={() => setRenaming(null)} /> : <strong>{n.name}</strong>}</td>
                  <td data-label="Status">
                    <span className={`status-pill ${n.revoked ? 'is-revoked' : n.online ? 'is-online' : ''}`}>
                      {n.revoked ? 'Revoked' : n.online ? 'Online' : 'Offline'}
                    </span>
                  </td>
                  <td data-label="OS / arch">{n.os ? `${n.os} / ${n.arch}` : '—'}</td>
                  <td data-label="Agent">{n.agent_version || '—'}</td>
                  <td data-label="Last seen" title={n.last_seen_ms ? formatDate(n.last_seen_ms) : undefined}>
                    {n.online ? 'now' : formatRelative(n.last_seen_ms, now)}
                  </td>
                  <td data-label="Enrolled">{formatDate(n.enrolled_at_ms)}</td>
                  <td className="row-actions">
                    <Button size="sm" variant="ghost" aria-label={`Rename ${n.name}`} title="Rename" onClick={() => setRenaming(n.id)}>
                      <Pencil size={14} aria-hidden="true" />
                    </Button>
                    <Button size="sm" variant="ghost" aria-label={`Re-enroll ${n.name}`} title="Re-enroll" disabled={busy} onClick={() => void reenroll(n)}>
                      <RotateCw size={14} aria-hidden="true" />
                    </Button>
                    {!n.revoked && (
                      <Button size="sm" variant="ghost" aria-label={`Revoke ${n.name}`} title="Revoke" onClick={() => setPending({ kind: 'revoke', node: n })}>
                        <Ban size={14} aria-hidden="true" />
                      </Button>
                    )}
                    {n.revoked && (
                      <Button size="sm" variant="ghost" aria-label={`Delete ${n.name}`} title="Delete" onClick={() => setPending({ kind: 'delete', node: n })}>
                        <Trash2 size={14} aria-hidden="true" />
                      </Button>
                    )}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}

      {pending && pending.kind !== 'reenroll' && (
        <Dialog
          title={pending.kind === 'revoke' ? `Revoke ${pending.node.name}?` : `Delete ${pending.node.name}?`}
          onClose={() => setPending(null)}
          footer={
            <>
              <Button onClick={() => setPending(null)}>Cancel</Button>
              <Button variant="danger" disabled={busy} onClick={confirm} data-autofocus>
                {pending.kind === 'revoke' ? 'Revoke' : 'Delete'}
              </Button>
            </>
          }
        >
          {pending.kind === 'revoke' ? (
            <p>
              The agent on {pending.node.name} is disconnected and can’t reconnect until you re-enroll it. Its files are
              not touched.
            </p>
          ) : (
            <p>
              This removes {pending.node.name} from Keepnet. Files on that machine are not touched. You can add it again
              later with a new join command.
            </p>
          )}
        </Dialog>
      )}
      {pending?.kind === 'reenroll' && (
        <Dialog
          title={`Re-enroll ${pending.node.name}`}
          onClose={() => setPending(null)}
          footer={
            <Button variant="primary" onClick={() => setPending(null)} data-autofocus>
              Done
            </Button>
          }
        >
          <JoinCommand token={pending.token} />
        </Dialog>
      )}
    </section>
  )
}
