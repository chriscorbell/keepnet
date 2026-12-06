import { ChevronRight } from 'lucide-react'
import { useEffect, useRef } from 'react'
import { browseHref } from '../../api/urls'
import { pathPrefix, pathSegments } from '../../app/paths'
import { usePhone } from '../../ui/hooks'
import { Link } from '../../ui/Link'
import { useDropTarget } from '../fileops/dnd'

/** One crumb. Every crumb above the current folder takes drops of Keepnet items. */
function Crumb({ node, dir, label, current }: { node: string; dir: string; label: string; current: boolean }) {
  const drop = useDropTarget(current ? null : { node, dir })
  return (
    <Link
      href={browseHref(node, dir)}
      aria-current={current ? 'page' : undefined}
      className={drop.state === 'valid' ? 'is-drop-valid' : drop.state === 'invalid' ? 'is-drop-invalid' : undefined}
      title={drop.state === 'invalid' ? (drop.reason ?? undefined) : undefined}
      {...drop.handlers}
    >
      {label}
    </Link>
  )
}

export function Breadcrumb({ node, path }: { node: string; path: string }) {
  const segments = pathSegments(path)
  const phone = usePhone()
  // On a phone a deep path collapses to "node / … / parent / current"; the … goes up to the folder above the parent.
  const collapsed = phone && segments.length > 3
  const first = collapsed ? segments.length - 2 : 0
  const ref = useRef<HTMLElement>(null)

  useEffect(() => {
    // Long paths scroll sideways on narrow screens; keep the current folder in view.
    const el = ref.current
    if (el) el.scrollLeft = el.scrollWidth
  }, [node, path])

  return (
    <nav className="breadcrumb" aria-label="Breadcrumb" ref={ref}>
      <ol>
        <li>
          <Crumb node={node} dir="/" label={node} current={segments.length === 0} />
        </li>
        {collapsed && (
          <li>
            <ChevronRight size={14} className="crumb-sep" aria-hidden="true" />
            <Link href={browseHref(node, pathPrefix(path, first))} aria-label={`Show ${segments[first - 1]}`} title={pathPrefix(path, first)}>
              …
            </Link>
          </li>
        )}
        {segments.map((segment, i) =>
          i < first ? null : (
          <li key={i}>
            <ChevronRight size={14} className="crumb-sep" aria-hidden="true" />
            <Crumb node={node} dir={pathPrefix(path, i + 1)} label={segment} current={i === segments.length - 1} />
          </li>
          ),
        )}
      </ol>
    </nav>
  )
}
