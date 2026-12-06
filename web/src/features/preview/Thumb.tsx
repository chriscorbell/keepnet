import { useEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { thumbHref } from '../../api/urls'
import type { FileEntry, PreviewCapabilities } from '../../proto/generated'
import { extensionOf, usePreviewCapabilities } from './capabilities'
import { thumbQueue, type ThumbResult } from './thumbQueue'

/** The set of extensions the hub can thumbnail right now, or null while that's unknown. */
export function useThumbExtensions(): ReadonlySet<string> | null {
  const state = usePreviewCapabilities()
  const caps = state.status === 'ready' ? state.caps : null
  return useMemo(() => thumbExtensionSet(caps), [caps])
}

export function thumbExtensionSet(caps: Pick<PreviewCapabilities, 'thumbnail_extensions'> | null): ReadonlySet<string> | null {
  return caps ? new Set(caps.thumbnail_extensions.map((e) => e.toLowerCase())) : null
}

/** Whether to ask the hub for a thumbnail of this entry. */
export function wantsThumb(entry: FileEntry, exts: ReadonlySet<string> | null): boolean {
  if (!exts || entry.kind !== 'file' || entry.unreadable || entry.size === 0) return false
  return exts.has(extensionOf(entry.name))
}

function useInView(ref: React.RefObject<HTMLElement | null>): boolean {
  // Without IntersectionObserver (old browsers, jsdom) every mounted tile counts as visible.
  const [inView, setInView] = useState(() => typeof IntersectionObserver === 'undefined')
  useEffect(() => {
    const el = ref.current
    if (!el || typeof IntersectionObserver === 'undefined') return
    const io = new IntersectionObserver(
      (entries) => {
        const last = entries[entries.length - 1]
        if (last) setInView(last.isIntersecting)
      },
      { rootMargin: '120px' },
    )
    io.observe(el)
    return () => io.disconnect()
  }, [ref])
  return inView
}

interface Props {
  node: string
  entry: FileEntry
  /** Shown until the thumbnail arrives, and when there isn't one. */
  fallback: ReactNode
  /** Keep this the same shape in grid tiles and list rows. */
  className?: string
}

/**
 * A thumbnail in a grid tile. It asks the queue only while it is on screen, gives the request
 * up when it scrolls away or unmounts, and fades in over the category icon.
 */
export function Thumb({ node, entry, fallback, className = 'thumb' }: Props) {
  const url = thumbHref(node, entry)
  // A new file at the same place (or another entry reusing this tile) starts over.
  return <ThumbInner key={url} url={url} fallback={fallback} className={className} />
}

function ThumbInner({ url, fallback, className }: { url: string; fallback: ReactNode; className: string }) {
  const ref = useRef<HTMLSpanElement>(null)
  const inView = useInView(ref)
  const [result, setResult] = useState<ThumbResult | null>(() => {
    const hit = thumbQueue.peek(url)
    return hit ? { url: hit } : null
  })
  const [shown, setShown] = useState(false)

  useEffect(() => {
    if (!inView) return
    return thumbQueue.request(url, setResult)
  }, [url, inView])

  const src = result && 'url' in result ? result.url : null
  return (
    <span ref={ref} className={className} data-thumb={src ? (shown ? 'loaded' : 'loading') : 'none'}>
      <span className="thumb-fallback">{fallback}</span>
      {src && (
        <img
          className="thumb-img"
          src={src}
          alt=""
          draggable={false}
          decoding="async"
          data-testid="thumb-img"
          onLoad={() => setShown(true)}
          onError={() => setResult({ failed: true })}
        />
      )}
    </span>
  )
}
