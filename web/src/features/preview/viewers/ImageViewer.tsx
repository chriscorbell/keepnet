import { Maximize2, Minimize2 } from 'lucide-react'
import { useEffect, useRef, useState } from 'react'
import type { ViewerProps } from '../types'
import { MetadataPanel } from './MetadataPanel'

/** Two fingers: spreading apart shows the actual size, pinching together fits it to the screen again. */
function usePinchToggle(stage: { current: HTMLElement | null }, setActual: (value: boolean) => void) {
  useEffect(() => {
    const el = stage.current
    if (!el) return
    let start = 0
    let done = false
    const gap = (e: TouchEvent) => Math.hypot(e.touches[0]!.clientX - e.touches[1]!.clientX, e.touches[0]!.clientY - e.touches[1]!.clientY)
    const onStart = (e: TouchEvent) => {
      done = false
      start = e.touches.length === 2 ? gap(e) : 0
    }
    const onMove = (e: TouchEvent) => {
      if (e.touches.length !== 2 || start === 0) return
      e.preventDefault()
      if (done) return
      const ratio = gap(e) / start
      if (ratio > 1.25) setActual(true)
      else if (ratio < 0.8) setActual(false)
      else return
      done = true
    }
    el.addEventListener('touchstart', onStart, { passive: true })
    el.addEventListener('touchmove', onMove, { passive: false })
    return () => {
      el.removeEventListener('touchstart', onStart)
      el.removeEventListener('touchmove', onMove)
    }
  }, [stage, setActual])
}

/**
 * Shows an image through a plain `<img>`, never inline: an SVG's scripts don't run there. The
 * default is fit-to-window; the button (or a click) switches to actual size with scrolling.
 */
export function ImageViewer({ node, entry, info, src }: ViewerProps) {
  // The viewer is keyed by file, so this state resets when the cursor moves.
  const [actual, setActual] = useState(false)
  const [failed, setFailed] = useState(false)
  const [loaded, setLoaded] = useState(false)
  const stage = useRef<HTMLDivElement>(null)
  usePinchToggle(stage, setActual)

  if (failed) {
    return (
      <MetadataPanel
        node={node}
        entry={entry}
        tone="error"
        message={
          info.kind === 'converted_image'
            ? 'The hub couldn’t convert this image. It may be damaged or too large.'
            : 'The browser couldn’t show this image. It may be damaged or in a format it doesn’t support.'
        }
      />
    )
  }

  const Icon = actual ? Minimize2 : Maximize2
  return (
    // The empty space around a fitted picture is the viewer's backdrop (a click there closes it).
    <div className={`imgview${actual ? ' is-actual' : ''}${loaded ? ' is-loaded' : ''}`} data-testid="image-viewer" data-backdrop={actual ? undefined : ''}>
      <div ref={stage} className="imgview-stage" data-backdrop={actual ? undefined : ''}>
        <img
          src={src}
          alt={entry.name}
          draggable={false}
          onLoad={() => setLoaded(true)}
          onError={() => setFailed(true)}
          onClick={() => setActual((a) => !a)}
          data-testid="preview-image"
        />
      </div>
      <button
        type="button"
        className="imgview-zoom"
        onClick={() => setActual((a) => !a)}
        aria-pressed={actual}
        aria-label={actual ? 'Fit to window' : 'Show actual size'}
        title={actual ? 'Fit to window' : 'Actual size'}
        data-testid="image-zoom"
      >
        <Icon size={16} aria-hidden="true" />
      </button>
    </div>
  )
}
