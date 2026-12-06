import { Network } from 'lucide-react'
import { useId, useState } from 'react'
import { describeError } from '../../api/client'
import type { IndexSettingsView, NetworkMount, NodeIndexSettings } from '../../proto/generated'
import * as api from './api'

interface Props {
  node: NodeIndexSettings
  online: boolean
  onSaved: (settings: IndexSettingsView) => void
}

/**
 * Network mounts the agent reported, each with a switch to index it. The PUT carries the full set
 * of opted-in mounts, so flipping one switch sends the others too.
 */
export function NetworkMounts({ node, online, onSaved }: Props) {
  const headingId = useId()
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)

  const toggle = async (mount: NetworkMount, on: boolean) => {
    const enabled = node.network_mounts
      .filter((m) => (m.mount_point === mount.mount_point ? on : m.enabled))
      .map((m) => m.mount_point)
    setBusy(true)
    setError(null)
    try {
      onSaved(await api.putNetworkMounts(node.node_id, enabled))
    } catch (e) {
      setError(describeError(e))
    } finally {
      setBusy(false)
    }
  }

  return (
    <section className="index-mounts" aria-labelledby={headingId}>
      <h4 id={headingId}>
        <Network size={14} aria-hidden="true" /> Network mounts
      </h4>
      {node.network_mounts.length === 0 ? (
        <p className="muted small">None reported by {node.node}.</p>
      ) : (
        <ul className="mount-list">
          {node.network_mounts.map((m) => (
            <li key={m.mount_point}>
              <label className="switch">
                <input
                  type="checkbox"
                  role="switch"
                  checked={m.enabled}
                  disabled={busy}
                  aria-label={`Index ${m.mount_point} on ${node.node}`}
                  onChange={(e) => void toggle(m, e.target.checked)}
                />
                <span className="mount-name">
                  <code>{m.mount_point}</code> <span className="muted">{m.fs_type}</span>
                </span>
              </label>
              {m.enabled && <span className="muted small">rescanned on a schedule, not watched</span>}
            </li>
          ))}
        </ul>
      )}
      <p className="hint">
        Network mounts are off by default, so a file server mounted on several machines isn&rsquo;t indexed once per machine.
        Turn one on here for the node that should own it. Opted-in mounts are rescanned on a schedule instead of
        watched.{online ? '' : ` ${node.node} is offline, so a change applies when it reconnects.`}
      </p>
      {error && (
        <p className="form-error" role="alert">
          {error}
        </p>
      )}
    </section>
  )
}
