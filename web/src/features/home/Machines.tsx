import { Server } from 'lucide-react'
import { browseHref } from '../../api/urls'
import { formatRelative } from '../../app/format'
import { usePrefs } from '../../app/prefs'
import type { NodeSummary, Pin } from '../../proto/generated'
import { Link } from '../../ui/Link'
import { CategoryIcon } from '../browser/icons'
import { startPathOf } from '../nodes/startFolder'
import { VolumeBars } from '../nodes/VolumeBars'

const OS_LABEL: Record<string, string> = { linux: 'Linux', macos: 'macOS', darwin: 'macOS', windows: 'Windows', freebsd: 'FreeBSD' }

/** "linux" -> "Linux", with the CPU when the agent reported one. */
export function osLabel(os: string, arch: string): string {
  const name = OS_LABEL[os.toLowerCase()] ?? os
  return [name, arch].filter(Boolean).join(' · ')
}

/** "Online", "Offline, last seen 5 min ago" or "Revoked". */
export function statusLabel(n: Pick<NodeSummary, 'online' | 'revoked' | 'last_seen_ms'>, now: number): string {
  if (n.revoked) return 'Credential revoked'
  if (n.online) return 'Online'
  return `Offline · last seen ${formatRelative(n.last_seen_ms, now)}`
}

/** One card per machine: status, last seen, system and disk usage. The card opens the machine at its start folder. */
export function MachineCards({ nodes, now }: { nodes: readonly NodeSummary[]; now: number }) {
  const prefs = usePrefs()
  return (
    <ul className="home-machines" aria-label="Machines">
      {nodes.map((n) => (
        <li key={n.id} className={`mcard${n.online ? '' : ' is-off'}`} data-testid="machine-card" data-node={n.name} data-online={n.online ? 'true' : 'false'}>
          <Link href={browseHref(n.name, startPathOf(n, prefs))} className="mcard-link" data-testid="machine-link">
            <span className={`dot ${n.online ? 'is-online' : ''}`} role="img" aria-label={n.online ? 'Online' : 'Offline'} />
            <Server size={16} aria-hidden="true" className="mcard-icon" />
            <strong className="mcard-name">{n.name}</strong>
          </Link>
          <p className="mcard-status" data-testid="machine-status">
            {statusLabel(n, now)}
          </p>
          {n.os && <p className="mcard-os">{osLabel(n.os, n.arch)}</p>}
          <VolumeBars node={n.name} volumes={n.volumes} />
        </li>
      ))}
    </ul>
  )
}

/**
 * Starred folders and files as chips. A folder navigates; a file opens in the viewer (`onOpenFile`).
 * Anything on an offline machine is dimmed (a folder's listing still comes from the index).
 */
export function StarredChips({
  pins,
  nodes,
  selectedKey = null,
  onOpenFile,
}: {
  pins: readonly Pin[]
  nodes: readonly NodeSummary[]
  /** The starred file open in the viewer, as `itemKey`. */
  selectedKey?: string | null
  onOpenFile: (pin: Pin) => void
}) {
  return (
    <ul className="home-pins" aria-label="Starred" data-testid="home-starred">
      {pins.map((p) => {
        const online = nodes.find((n) => n.name === p.node)?.online ?? false
        const title = `${p.node}:${p.path}${online ? '' : ' (offline)'}`
        const inner = (
          <>
            <CategoryIcon category={p.kind === 'dir' ? 'folder' : p.category} size={16} />
            <span className="chip-name">{p.name}</span>
            <span className="chip-node">{p.node}</span>
          </>
        )
        return (
          <li key={p.id}>
            {p.kind === 'dir' ? (
              <Link
                href={browseHref(p.node, p.path)}
                className={`chip${online ? '' : ' is-off'}`}
                data-testid="home-starred-item"
                data-kind="dir"
                title={title}
              >
                {inner}
              </Link>
            ) : (
              <button
                type="button"
                className={`chip${online ? '' : ' is-off'}${selectedKey === `${p.node}\n${p.path}` ? ' is-selected' : ''}`}
                data-testid="home-starred-item"
                data-kind="file"
                title={title}
                onClick={() => onOpenFile(p)}
              >
                {inner}
              </button>
            )}
          </li>
        )
      })}
    </ul>
  )
}
