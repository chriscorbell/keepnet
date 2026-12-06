import { Compartment, EditorState } from '@codemirror/state'
import { openSearchPanel, search, highlightSelectionMatches } from '@codemirror/search'
import {
  drawSelection,
  EditorView,
  highlightSpecialChars,
  keymap,
  lineNumbers,
} from '@codemirror/view'
import { Search, WrapText } from 'lucide-react'
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { formatSize } from '../../../../app/format'
import { useTheme } from '../../../../app/theme'
import { Button } from '../../../../ui/Button'
import { Spinner } from '../../../../ui/Spinner'
import { isFindShortcut, viewerOwnsFind } from '../../findShortcut'
import type { ViewerProps } from '../../types'
import { ChunkDecoder, fetchChunk, looksBinary, type Chunk } from './chunks'
import { editorTheme, highlighting } from './cmTheme'
import { canEdit } from './editable'
import { viewerKeymap } from './keys'
import { matchLanguage } from './language'
import './text.css'

type Phase =
  | { kind: 'loading' }
  | { kind: 'ready' }
  | { kind: 'empty' }
  | { kind: 'binary' }
  | { kind: 'error'; message: string }

interface Progress {
  loaded: number
  total: number | null
  done: boolean
  loadingMore: boolean
  moreError: string | null
}

const START: Progress = { loaded: 0, total: null, done: false, loadingMore: false, moreError: null }

/** Controller the buttons talk to; rebuilt for every `src`. */
interface Controller {
  loadMore: () => void
  showAnyway: () => void
  find: () => void
}

const themeSlot = new Compartment()
const wrapSlot = new Compartment()
const languageSlot = new Compartment()
const editSlot = new Compartment()

function message(e: unknown): string {
  return e instanceof Error ? e.message : 'Something went wrong'
}

/**
 * Read-only text and code viewer. The file arrives in Range chunks of
 * `capabilities.text_chunk_bytes` (the first one immediately, the next ones when the reader
 * scrolls near the end or presses "Load more"), is decoded as streaming UTF-8 and appended
 * to a CodeMirror document. Highlighting is loaded per language on demand.
 *
 * M4 seam: `canEdit()` (see editable.ts) decides whether the editor accepts edits. It is off
 * in M3, so nothing here saves; M4 adds the save bar and passes `onSave`.
 */
export default function TextViewer({ entry, src, capabilities, onSave }: ViewerProps) {
  const hostRef = useRef<HTMLDivElement>(null)
  const rootRef = useRef<HTMLDivElement>(null)
  const viewRef = useRef<EditorView | null>(null)
  const controllerRef = useRef<Controller | null>(null)
  const [phase, setPhase] = useState<Phase>({ kind: 'loading' })
  const [progress, setProgress] = useState<Progress>(START)
  const [attempt, setAttempt] = useState(0)
  const [wrapOverride, setWrapOverride] = useState<boolean | null>(null)
  const [theme] = useTheme()

  const language = useMemo(() => matchLanguage(entry.name), [entry.name])
  const wrap = wrapOverride ?? language === null
  const chunkBytes = Math.max(64 * 1024, capabilities.text_chunk_bytes)
  const tooBigToEdit = entry.size > capabilities.text_edit_max_bytes
  const editable = canEdit({
    hasSave: onSave !== undefined,
    size: entry.size,
    maxBytes: capabilities.text_edit_max_bytes,
    fullyLoaded: progress.done,
    isText: phase.kind === 'ready',
  })

  // Latest values the loader needs without re-running it.
  const live = useRef({ wrap, dark: theme === 'dark', editable, language })
  live.current = { wrap, dark: theme === 'dark', editable, language }

  useEffect(() => {
    const ac = new AbortController()
    const decoder = new ChunkDecoder()
    let offset = 0
    let done = false
    let busy = false
    let view: EditorView | null = null
    let held: Chunk | null = null
    let scroller: HTMLElement | null = null

    setPhase({ kind: 'loading' })
    setProgress(START)

    const nearEnd = () =>
      scroller !== null &&
      scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight < scroller.clientHeight * 1.5

    const maybeLoadMore = () => {
      if (!done && !busy && view && nearEnd()) void loadMore()
    }

    const apply = (chunk: Chunk) => {
      offset += chunk.bytes.length
      done = chunk.done || chunk.bytes.length === 0
      const text = decoder.decode(chunk.bytes, done)
      if (view && text) view.dispatch({ changes: { from: view.state.doc.length, insert: text } })
      setProgress((p) => ({
        ...p,
        loaded: offset,
        total: chunk.total ?? p.total,
        done,
        loadingMore: false,
        moreError: null,
      }))
    }

    async function loadMore() {
      if (busy || done || ac.signal.aborted) return
      busy = true
      setProgress((p) => ({ ...p, loadingMore: true, moreError: null }))
      try {
        const chunk = await fetchChunk(src, offset, chunkBytes, ac.signal)
        if (ac.signal.aborted) return
        apply(chunk)
      } catch (e) {
        if (ac.signal.aborted) return
        setProgress((p) => ({ ...p, loadingMore: false, moreError: message(e) }))
        busy = false
        return
      }
      busy = false
      // Defer so CodeMirror has measured the new content.
      requestAnimationFrame(maybeLoadMore)
    }

    function begin(first: Chunk) {
      const host = hostRef.current
      if (!host || ac.signal.aborted) return
      offset = first.bytes.length
      done = first.done
      const initial = decoder.decode(first.bytes, done)
      const state = EditorState.create({
        doc: initial,
        extensions: [
          lineNumbers(),
          highlightSpecialChars(),
          drawSelection(),
          highlighting,
          highlightSelectionMatches(),
          search({ top: true }),
          keymap.of(viewerKeymap),
          themeSlot.of(editorTheme(live.current.dark)),
          wrapSlot.of(live.current.wrap ? EditorView.lineWrapping : []),
          languageSlot.of([]),
          editSlot.of(readOnlyExtensions(!live.current.editable)),
          // Not contenteditable while read-only, so it needs a tab stop of its own to take focus and keys.
          EditorView.contentAttributes.of({ 'aria-label': 'File contents', tabindex: '0' }),
        ],
      })
      view = new EditorView({ state, parent: host })
      viewRef.current = view
      scroller = view.scrollDOM
      scroller.addEventListener('scroll', maybeLoadMore, { passive: true })
      setPhase({ kind: 'ready' })
      setProgress((p) => ({ ...p, loaded: offset, total: first.total ?? p.total, done }))

      const desc = live.current.language
      if (desc) {
        desc.load().then(
          (support) => {
            if (view && !ac.signal.aborted) view.dispatch({ effects: languageSlot.reconfigure(support) })
          },
          () => undefined, // no highlighting is fine
        )
      }
      requestAnimationFrame(maybeLoadMore)
    }

    controllerRef.current = {
      loadMore: () => void loadMore(),
      showAnyway: () => {
        if (held) begin(held)
        held = null
      },
      find: () => {
        if (!view) return
        view.focus()
        openSearchPanel(view)
      },
    }

    void (async () => {
      try {
        const first = await fetchChunk(src, 0, chunkBytes, ac.signal)
        if (ac.signal.aborted) return
        if (first.bytes.length === 0) {
          setPhase({ kind: 'empty' })
          return
        }
        if (looksBinary(first.bytes)) {
          held = first
          setPhase({ kind: 'binary' })
          return
        }
        begin(first)
      } catch (e) {
        if (!ac.signal.aborted) setPhase({ kind: 'error', message: message(e) })
      }
    })()

    return () => {
      ac.abort()
      scroller?.removeEventListener('scroll', maybeLoadMore)
      view?.destroy()
      if (viewRef.current === view) viewRef.current = null
      controllerRef.current = null
    }
  }, [src, chunkBytes, attempt])

  // Settings that change while the viewer stays open.
  useEffect(() => {
    viewRef.current?.dispatch({ effects: wrapSlot.reconfigure(wrap ? EditorView.lineWrapping : []) })
  }, [wrap])
  useEffect(() => {
    viewRef.current?.dispatch({ effects: themeSlot.reconfigure(editorTheme(theme === 'dark')) })
  }, [theme])
  useEffect(() => {
    viewRef.current?.dispatch({ effects: editSlot.reconfigure(readOnlyExtensions(!editable)) })
  }, [editable])

  // Ctrl/Cmd+F opens the editor's own search (the browser's can't see unrendered lines).
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (!isFindShortcut(e) || e.defaultPrevented) return
      if (!viewRef.current || !viewerOwnsFind(rootRef.current, document.activeElement)) return
      e.preventDefault()
      controllerRef.current?.find()
    }
    document.addEventListener('keydown', onKey)
    return () => document.removeEventListener('keydown', onKey)
  }, [])

  const find = useCallback(() => controllerRef.current?.find(), [])
  const ready = phase.kind === 'ready'
  const status = progress.done
    ? formatSize(progress.total ?? progress.loaded)
    : `${formatSize(progress.loaded)} of ${progress.total !== null ? formatSize(progress.total) : formatSize(entry.size)} loaded`

  return (
    <div ref={rootRef} className="text-viewer" data-quicklook-content>
      <div className="text-bar">
        <div className="text-bar-info">
          {ready && (
            <>
              <span>{language?.name ?? 'Plain text'}</span>
              <span>{status}</span>
              {tooBigToEdit && (
                <span className="text-bar-note">Read-only: over {formatSize(capabilities.text_edit_max_bytes)}</span>
              )}
              {!progress.done && progress.moreError && (
                <span className="text-bar-note" role="alert" style={{ color: 'var(--danger)' }}>
                  Couldn't load more: {progress.moreError}
                </span>
              )}
            </>
          )}
        </div>
        {ready && !progress.done && (
          <Button
            size="sm"
            onClick={() => controllerRef.current?.loadMore()}
            disabled={progress.loadingMore}
          >
            {progress.loadingMore ? 'Loading…' : progress.moreError ? 'Retry' : 'Load more'}
          </Button>
        )}
        {ready && (
          <>
            <button
              type="button"
              className="icon-btn"
              aria-label="Find in text"
              title="Find (Ctrl/Cmd+F)"
              onClick={find}
            >
              <Search size={16} aria-hidden="true" />
            </button>
            <button
              type="button"
              className="icon-btn"
              aria-label="Wrap long lines"
              aria-pressed={wrap}
              title="Wrap long lines"
              onClick={() => setWrapOverride(!wrap)}
            >
              <WrapText size={16} aria-hidden="true" />
            </button>
          </>
        )}
      </div>
      <div className="text-body">
        <div ref={hostRef} className="text-host" style={{ display: ready ? undefined : 'none' }} />
        {phase.kind === 'loading' && (
          <div className="text-state">
            <Spinner label="Loading file" />
          </div>
        )}
        {phase.kind === 'empty' && <div className="text-state">This file is empty.</div>}
        {phase.kind === 'binary' && (
          <div className="text-state">
            <p>This looks like a binary file, so there's no text preview.</p>
            <Button size="sm" onClick={() => controllerRef.current?.showAnyway()}>
              Show as text anyway
            </Button>
          </div>
        )}
        {phase.kind === 'error' && (
          <div className="text-state is-error" role="alert">
            <p>Couldn't load this file: {phase.message}</p>
            <Button size="sm" onClick={() => setAttempt((n) => n + 1)}>
              Try again
            </Button>
          </div>
        )}
      </div>
    </div>
  )
}

/**
 * Read-only unless the viewer is in edit mode (never in M3). A read-only view isn't
 * contenteditable at all (no caret, no on-screen keyboard on a phone); selecting and copying
 * still work.
 */
function readOnlyExtensions(readOnly: boolean) {
  return [EditorState.readOnly.of(readOnly), EditorView.editable.of(!readOnly)]
}
