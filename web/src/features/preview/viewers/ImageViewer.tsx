import { Maximize2, Minimize2 } from 'lucide-react'
import { useState } from 'react'
import type { ViewerProps } from '../types'
import { MetadataPanel } from './MetadataPanel'

/**
 * Shows an image through a plain `<img>`, never inline: an SVG's scripts don't run there. The
 * default is fit-to-panel; the button (or a click) switches to actual size with scrolling.
 */
export function ImageViewer({ node, entry, info, src }: ViewerProps) {
  // The viewer is keyed by file, so this state resets when the cursor moves.
  const [actual, setActual] = useState(false)
  const [failed, setFailed] = useState(false)
  const [loaded, setLoaded] = useState(false)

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
    <div className={`imgview${actual ? ' is-actual' : ''}${loaded ? ' is-loaded' : ''}`} data-testid="image-viewer">
      <div className="imgview-stage">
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
        aria-label={actual ? 'Fit to panel' : 'Show actual size'}
        title={actual ? 'Fit to panel' : 'Actual size'}
        data-testid="image-zoom"
      >
        <Icon size={16} aria-hidden="true" />
      </button>
    </div>
  )
}
