import { HardDrive, Server } from 'lucide-react'
import { browseHref } from '../../api/urls'
import { formatRelative, formatSize } from '../../app/format'
import type { NodeSummary, Volume } from '../../proto/generated'
import { Link } from '../../ui/Link'
import { grandTotal, staleReason, totalOf, usageOf, type Usage } from './volumes'

function Bar({ usage, label }: { usage: Usage; label: string }) {
  return (
    <span
      className={`st-bar${usage.full ? ' is-full' : ''}`}
      role="progressbar"
      aria-label={label}
      aria-valuemin={0}
      aria-valuemax={100}
      aria-valuenow={usage.percent}
      aria-valuetext={`${usage.percent}% used`}
    >
      <span style={{ width: `${usage.ratio * 100}%` }} />
    </span>
  )
}

function VolumeRow({ node, volume }: { node: string; volume: Volume }) {
  const usage = usageOf(volume)
  const named = volume.label && volume.label !== volume.mount_point
  return (
    <li className="st-vol" data-testid="storage-volume" data-node={node} data-mount={volume.mount_point}>
      <div className="st-vol-head">
        <HardDrive size={15} aria-hidden="true" className="st-vol-icon" />
        <Link href={browseHref(node, volume.mount_point)} className="st-vol-link" title={`Open ${volume.mount_point} on ${node}`}>
          <span className="st-vol-name">{named ? volume.label : volume.mount_point}</span>
          {named && <span className="st-vol-mount">{volume.mount_point}</span>}
        </Link>
        <span className="st-vol-pct" data-testid="storage-volume-percent">
          {usage.percent}%
        </span>
      </div>
      <Bar usage={usage} label={`${named ? volume.label : volume.mount_point} on ${node}`} />
      <div className="st-vol-nums">
        <span data-testid="storage-volume-used">
          {formatSize(usage.used)} used of {formatSize(usage.total)}
        </span>
        <span data-testid="storage-volume-free">{formatSize(usage.free)} free</span>
      </div>
    </li>
  )
}

function MachineCard({ node, now }: { node: NodeSummary; now: number }) {
  const total = totalOf(node.volumes)
  const stale = staleReason(node)
  return (
    <li
      className={`st-machine-card${stale ? ' is-off' : ''}`}
      data-testid="storage-machine-card"
      data-node={node.name}
      data-online={node.online ? 'true' : 'false'}
    >
      <div className="st-card-head">
        <span className={`dot${node.online ? ' is-online' : ''}`} role="img" aria-label={node.online ? 'Online' : 'Offline'} />
        <Server size={16} aria-hidden="true" className="st-card-icon" />
        <Link href={browseHref(node.name, node.start_path ?? '/')} className="st-card-name">
          {node.name}
        </Link>
        {stale && (
          <span className="st-last-known" data-testid="storage-last-known">
            {stale === 'Offline' ? `Last known · seen ${formatRelative(node.last_seen_ms, now)}` : `${stale} · last known`}
          </span>
        )}
      </div>
      {node.volumes.length > 0 ? (
        <>
          <p className="st-card-sum" data-testid="storage-machine-sum">
            {formatSize(total.used)} used of {formatSize(total.total)} · {formatSize(total.free)} free
          </p>
          <ul className="st-vols" aria-label={`Volumes on ${node.name}`}>
            {node.volumes.map((v) => (
              <VolumeRow key={v.mount_point} node={node.name} volume={v} />
            ))}
          </ul>
        </>
      ) : (
        <p className="st-card-none">No disk information{node.online ? ' yet' : ' from this machine'}.</p>
      )}
    </li>
  )
}

/** Disk usage per machine, with a summary of all of them. */
export function VolumesSection({ nodes, now }: { nodes: readonly NodeSummary[]; now: number }) {
  const total = grandTotal(nodes)
  const offline = nodes.filter((n) => !n.online).length
  const withDisks = nodes.filter((n) => n.volumes.length > 0)
  return (
    <section className="st-section" aria-labelledby="st-volumes-h" data-testid="storage-volumes">
      <div className="st-summary" data-testid="storage-summary">
        <div className="st-summary-text">
          <h2 id="st-volumes-h">Disk usage</h2>
          {total.total > 0 ? (
            <p className="st-summary-big">
              <strong>{formatSize(total.used)}</strong> used of {formatSize(total.total)}
            </p>
          ) : (
            <p className="st-summary-big">No disk information yet</p>
          )}
          <p className="st-summary-sub">
            {total.total > 0 && <>{formatSize(total.free)} free · </>}
            {nodes.length} {nodes.length === 1 ? 'machine' : 'machines'}
            {offline > 0 && <> · {offline} offline, last known numbers</>}
          </p>
        </div>
        {total.total > 0 && withDisks.length > 0 && <Bar usage={total} label="All machines" />}
      </div>
      <ul className="st-machines" aria-label="Machines">
        {nodes.map((n) => (
          <MachineCard key={n.id} node={n} now={now} />
        ))}
      </ul>
    </section>
  )
}
