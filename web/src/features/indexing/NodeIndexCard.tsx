import { CloudOff, RefreshCw, TriangleAlert } from 'lucide-react'
import { useState } from 'react'
import { describeError } from '../../api/client'
import { formatDate } from '../../app/format'
import type { ExclusionReason, IndexPhase, IndexSettingsView, NodeIndexSettings, NodeIndexStatus } from '../../proto/generated'
import { Button } from '../../ui/Button'
import * as api from './api'
import { NetworkMounts } from './NetworkMounts'
import { formatSpan, formatWhen } from './time'

type Tone = 'ok' | 'busy' | 'idle'

const PHASES: Record<IndexPhase, { label: string; tone: Tone }> = {
  starting: { label: 'Starting', tone: 'busy' },
  walking: { label: 'Walking', tone: 'busy' },
  reconciling: { label: 'Reconciling', tone: 'busy' },
  watching: { label: 'Watching', tone: 'ok' },
  disabled: { label: 'Off', tone: 'idle' },
}

const REASONS: Record<ExclusionReason, string> = {
  pseudo: 'system filesystem',
  overlay: 'container layer',
  network: 'network mount, not opted in',
  config: 'outside the configured roots',
}

/** What to say in the phase pill, and an optional sentence under it. */
export function describePhase(n: NodeIndexStatus): { label: string; tone: Tone; note?: string } {
  if (!n.supported) {
    return {
      label: 'Not supported',
      tone: 'idle',
      note: n.online
        ? 'This agent is too old to index its files. Update it to turn indexing on.'
        : "No indexing reported. This agent is too old, or it hasn't connected since indexing was added.",
    }
  }
  if (!n.agent) return { label: 'Waiting', tone: 'idle', note: 'No status reported yet.' }
  if (n.agent.phase === 'disabled') {
    return { ...PHASES.disabled, note: 'Indexing is turned off in this agent’s config, so its files are not searchable.' }
  }
  // A phase from a newer agent isn't in the table.
  return (PHASES[n.agent.phase] as { label: string; tone: Tone } | undefined) ?? { label: 'Unknown', tone: 'idle' }
}

const count = (n: number) => n.toLocaleString()

interface Props {
  status: NodeIndexStatus
  settings: NodeIndexSettings | undefined
  now: number
  onSettings: (settings: IndexSettingsView) => void
  onRefresh: () => void
}

export function NodeIndexCard({ status: n, settings, now, onSettings, onRefresh }: Props) {
  const [busy, setBusy] = useState(false)
  const [message, setMessage] = useState<string | null>(null)
  const [error, setError] = useState<string | null>(null)

  const agent = n.agent
  const phase = describePhase(n)
  const canRescan = n.supported && agent?.phase !== 'disabled'
  const walking = agent?.walk && (agent.phase === 'walking' || agent.phase === 'reconciling') ? agent.walk : null
  const offlineReason = `${n.node} is offline. A rescan needs the node online.`

  const rescan = async () => {
    setBusy(true)
    setMessage(null)
    setError(null)
    try {
      await api.rescanNode(n.node_id)
      setMessage('Rescan requested.')
      onRefresh()
    } catch (e) {
      setError(describeError(e))
    } finally {
      setBusy(false)
    }
  }

  return (
    <article
      className={`index-card${n.online ? '' : ' is-offline'}`}
      aria-labelledby={`index-node-${n.node_id}`}
      data-testid="index-node"
      data-node={n.node}
      data-phase={n.supported ? (agent?.phase ?? 'waiting') : 'unsupported'}
    >
      <header className="index-card-head">
        <h3 id={`index-node-${n.node_id}`}>{n.node}</h3>
        <span className={`status-pill tone-${phase.tone}`} data-testid="index-phase">
          {phase.label}
        </span>
        {!n.online && (
          <span className="status-pill">
            <CloudOff size={12} aria-hidden="true" /> Offline
          </span>
        )}
        <div className="index-card-actions">
          {canRescan &&
            (n.online ? (
              <Button size="sm" onClick={() => void rescan()} disabled={busy || agent?.phase === 'walking'} aria-label={`Rescan ${n.node} now`}
                title={agent?.phase === 'walking' ? `${n.node} is already scanning` : undefined}>
                <RefreshCw size={14} aria-hidden="true" /> Rescan now
              </Button>
            ) : (
              <Button size="sm" disabled aria-label={`Rescan ${n.node} now`} title={offlineReason} aria-description={offlineReason}>
                <RefreshCw size={14} aria-hidden="true" /> Rescan now
              </Button>
            ))}
        </div>
      </header>

      {!n.online && n.supported && <p className="muted small">Offline: showing the last known status.</p>}
      {phase.note && <p className="muted small">{phase.note}</p>}
      {message && (
        <p className="small" role="status">
          {message}
        </p>
      )}
      {error && (
        <p className="form-error" role="alert">
          {error}
        </p>
      )}

      {agent && agent.errors.length > 0 && (
        <div className="index-errors" role="alert" data-testid="index-errors">
          <TriangleAlert size={16} aria-hidden="true" />
          <ul>
            {agent.errors.map((e, i) => (
              <li key={`${i}:${e}`}>{e}</li>
            ))}
          </ul>
        </div>
      )}

      {walking && (
        <div className="index-walk" data-testid="index-walk">
          <div className="progress" role="progressbar" aria-label={`${n.node} scan progress`} aria-valuetext="In progress">
            <div className={n.online ? 'progress-bar is-active' : 'progress-bar'} />
          </div>
          <span>
            {agent?.phase === 'reconciling' ? 'Reconciling' : 'Scanning'}: {count(walking.dirs)} folders, {count(walking.entries)} entries
            {n.online ? ` · ${formatSpan(now - walking.started_ms)} so far` : ''}
          </span>
        </div>
      )}

      {n.supported && (
        <dl className="index-stats">
          <div>
            <dt>Entries</dt>
            <dd data-testid="index-entries">{count(n.entries)}</dd>
          </div>
          {agent && (
            <>
              <div>
                <dt>Watched folders</dt>
                <dd>{count(agent.watched_dirs)}</dd>
              </div>
              <div>
                <dt title="Folders covered by scheduled rescans: watch limit reached, network mounts or watch errors">
                  Unwatched folders
                </dt>
                <dd>{count(agent.unwatched_dirs)}</dd>
              </div>
              <div>
                <dt>Last full scan</dt>
                <dd title={agent.last_full_scan_ms ? formatDate(agent.last_full_scan_ms) : undefined}>
                  {agent.last_full_scan_ms ? formatWhen(agent.last_full_scan_ms, now) : 'not yet'}
                </dd>
              </div>
              <div>
                <dt>Next rescan</dt>
                <dd title={agent.next_rescan_ms ? formatDate(agent.next_rescan_ms) : undefined}>
                  {agent.next_rescan_ms ? formatWhen(agent.next_rescan_ms, now) : '—'}
                </dd>
              </div>
            </>
          )}
          <div>
            <dt>Last update</dt>
            <dd title={n.last_update_ms ? formatDate(n.last_update_ms) : undefined}>{formatWhen(n.last_update_ms, now)}</dd>
          </div>
        </dl>
      )}

      {agent && (agent.roots.length > 0 || agent.excluded.length > 0) && (
        <div className="index-details">
          {agent.roots.length > 0 && (
            <p className="small">
              <span className="muted">Roots: </span>
              {agent.roots.map((r) => (
                <code key={r}>{r}</code>
              ))}
            </p>
          )}
          {agent.excluded.length > 0 && (
            <details>
              <summary>
                {agent.excluded.length} excluded {agent.excluded.length === 1 ? 'mount' : 'mounts'}
              </summary>
              <ul className="excluded-list">
                {agent.excluded.map((m) => (
                  <li key={m.mount_point}>
                    <code>{m.mount_point}</code> <span className="muted">{m.fs_type} · {REASONS[m.reason] ?? 'excluded'}</span>
                  </li>
                ))}
              </ul>
            </details>
          )}
        </div>
      )}

      {n.supported && settings && <NetworkMounts node={settings} online={n.online} onSaved={onSettings} />}
    </article>
  )
}
