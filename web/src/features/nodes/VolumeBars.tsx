import type { Volume } from '../../proto/generated'
import { formatSize } from '../../app/format'
import { browseHref } from '../../api/urls'
import { Link } from '../../ui/Link'

export function volumeTitle(v: Volume): string {
  const pct = v.total_bytes > 0 ? Math.round((v.used_bytes / v.total_bytes) * 100) : 0
  return `${v.label} (${v.mount_point}): ${formatSize(v.used_bytes)} used of ${formatSize(v.total_bytes)} (${pct}%), ${formatSize(v.free_bytes)} free`
}

/** One thin usage bar per volume. Used/total shows on hover (title). */
export function VolumeBars({ node, volumes }: { node: string; volumes: Volume[] }) {
  if (volumes.length === 0) return null
  return (
    <ul className="volume-list" aria-label={`Volumes on ${node}`}>
      {volumes.map((v) => {
        const ratio = v.total_bytes > 0 ? Math.min(1, v.used_bytes / v.total_bytes) : 0
        return (
          <li key={v.mount_point}>
            <Link
              href={browseHref(node, v.mount_point)}
              className="volume"
              title={volumeTitle(v)}
              data-testid="volume-item"
            >
              <span className="volume-label">{v.mount_point === '/' ? '/' : v.label || v.mount_point}</span>
              <span
                className={`volume-bar${ratio > 0.9 ? ' is-full' : ''}`}
                role="progressbar"
                aria-label={`${v.label} usage`}
                aria-valuemin={0}
                aria-valuemax={100}
                aria-valuenow={Math.round(ratio * 100)}
              >
                <span style={{ width: `${ratio * 100}%` }} />
              </span>
            </Link>
          </li>
        )
      })}
    </ul>
  )
}
