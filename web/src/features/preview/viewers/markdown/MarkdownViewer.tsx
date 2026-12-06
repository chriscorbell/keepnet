import { lazy, Suspense, useEffect, useRef, useState } from 'react'
import { formatSize } from '../../../../app/format'
import { Button } from '../../../../ui/Button'
import { Spinner } from '../../../../ui/Spinner'
import type { ViewerProps } from '../../types'
import { ChunkDecoder, fetchChunk, looksBinary } from '../text/chunks'
import './markdown.css'
import { MAX_RENDER_BYTES, renderMarkdown } from './render'

// The editor only loads if someone switches to Source.
const TextViewer = lazy(() => import('../text/TextViewer'))

type Load =
  | { kind: 'loading' }
  | { kind: 'error'; message: string }
  | { kind: 'binary' }
  | { kind: 'ready'; text: string; truncated: boolean }

/** Rendered Markdown (sanitized, no remote content) with a Source view. */
export default function MarkdownViewer(props: ViewerProps) {
  const { node, entry, src } = props
  const [mode, setMode] = useState<'rendered' | 'source'>(props.autoFocusEditor ? 'source' : 'rendered')
  const [attempt, setAttempt] = useState(0)
  // A result belongs to the src and attempt it was fetched for; anything else is "loading".
  const key = `${src}#${attempt}`
  const [result, setResult] = useState<{ key: string; load: Load } | null>(null)
  const load: Load = result?.key === key ? result.load : { kind: 'loading' }
  const proseRef = useRef<HTMLDivElement>(null)

  useEffect(() => {
    const ac = new AbortController()
    const finish = (load: Load) => setResult({ key, load })
    fetchChunk(src, 0, MAX_RENDER_BYTES, ac.signal).then(
      (chunk) => {
        if (ac.signal.aborted) return
        if (looksBinary(chunk.bytes)) return finish({ kind: 'binary' })
        const truncated = !chunk.done
        const text = new ChunkDecoder().decode(chunk.bytes, !truncated)
        finish({ kind: 'ready', text, truncated })
      },
      (e: unknown) => {
        if (!ac.signal.aborted) finish({ kind: 'error', message: e instanceof Error ? e.message : 'Something went wrong' })
      },
    )
    return () => ac.abort()
  }, [src, key])

  const text = load.kind === 'ready' ? load.text : null
  useEffect(() => {
    const el = proseRef.current
    if (!el || text === null || mode !== 'rendered') return
    el.replaceChildren(renderMarkdown(text, { node, filePath: entry.path }))
    if (el.parentElement) el.parentElement.scrollTop = 0
  }, [text, node, entry.path, mode])

  return (
    <div className="md-viewer">
      <div className="md-bar">
        <div className="md-toggle" role="group" aria-label="View">
          <button type="button" aria-pressed={mode === 'rendered'} onClick={() => setMode('rendered')}>
            Rendered
          </button>
          <button type="button" aria-pressed={mode === 'source'} onClick={() => setMode('source')}>
            Source
          </button>
        </div>
        {mode === 'rendered' && load.kind === 'ready' && load.truncated && (
          <span className="md-note">
            Showing the first {formatSize(MAX_RENDER_BYTES)} of {formatSize(entry.size)}. Switch to Source for the rest.
          </span>
        )}
      </div>
      <div className="md-body">
        {mode === 'source' ? (
          <Suspense fallback={<MdState><Spinner label="Loading viewer" /></MdState>}>
            <TextViewer {...props} />
          </Suspense>
        ) : load.kind === 'loading' ? (
          <MdState><Spinner label="Loading file" /></MdState>
        ) : load.kind === 'error' ? (
          <MdState error>
            <p>Couldn't load this file: {load.message}</p>
            <Button size="sm" onClick={() => setAttempt((n) => n + 1)}>Try again</Button>
          </MdState>
        ) : load.kind === 'binary' ? (
          <MdState>
            <p>This doesn't look like text, so there's no rendered view.</p>
            <Button size="sm" onClick={() => setMode('source')}>Open as text</Button>
          </MdState>
        ) : (
          <div className="md-prose" tabIndex={0} data-quicklook-content aria-label={`${entry.name}, rendered`}>
            <div ref={proseRef} className="md-prose-inner" />
          </div>
        )}
      </div>
    </div>
  )
}

function MdState({ children, error = false }: { children: React.ReactNode; error?: boolean }) {
  return <div className={`md-state${error ? ' is-error' : ''}`}>{children}</div>
}
