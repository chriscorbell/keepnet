import { ChevronRight } from 'lucide-react'
import { useEffect, useRef } from 'react'
import { browseHref } from '../../api/urls'
import { pathPrefix, pathSegments } from '../../app/paths'
import { Link } from '../../ui/Link'

export function Breadcrumb({ node, path }: { node: string; path: string }) {
  const segments = pathSegments(path)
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
          <Link href={browseHref(node, '/')} aria-current={segments.length === 0 ? 'page' : undefined}>
            {node}
          </Link>
        </li>
        {segments.map((segment, i) => {
          const last = i === segments.length - 1
          return (
            <li key={i}>
              <ChevronRight size={14} className="crumb-sep" aria-hidden="true" />
              <Link href={browseHref(node, pathPrefix(path, i + 1))} aria-current={last ? 'page' : undefined}>
                {segment}
              </Link>
            </li>
          )
        })}
      </ol>
    </nav>
  )
}
