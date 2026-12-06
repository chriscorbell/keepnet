import { history } from '@codemirror/commands'
import { Compartment, EditorState, type Text } from '@codemirror/state'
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
import { describeError, isApiError } from '../../../../api/client'
import { formatSize } from '../../../../app/format'
import { useTheme } from '../../../../app/theme'
import { Button } from '../../../../ui/Button'
import { Spinner } from '../../../../ui/Spinner'
import { isFindShortcut, viewerOwnsFind } from '../../findShortcut'
import { statFile } from '../../saveText'
import type { SaveBaseline, ViewerProps } from '../../types'
import { ChunkDecoder, fetchChunk, looksBinary, type Chunk } from './chunks'
import { editorTheme, highlighting } from './cmTheme'
import { canEdit, readOnlyNote } from './editable'
import { editKeymap, viewerKeymap } from './keys'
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

const BOM = '\uFEFF'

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

/** A save that failed: the file changed on disk, or something else. */
type SaveProblem = { kind: 'stale' } | { kind: 'error'; message: string }

function message(e: unknown): string {
  return e instanceof Error ? e.message : 'Something went wrong'
}

/**
 * Text and code viewer, and a small editor for files the hub can save. The file arrives in Range chunks of
 * `capabilities.text_chunk_bytes` (the first one immediately, the next ones when the reader
 * scrolls near the end or presses "Load more"), is decoded as streaming UTF-8 and appended
 * to a CodeMirror document. Highlighting is loaded per language on demand.
 *
 * Editing: `canEdit()` (see editable.ts) decides whether the editor accepts edits: the caller
 * passed `onSave`, the file is within `text_edit_max_bytes`, it is loaded completely and it is
 * valid UTF-8. A save bar then tracks unsaved changes. Saves send the size and mtime the viewer
 * last saw; when the file changed on disk the hub refuses (`stale`) and the user chooses between
 * overwriting, reloading and copying their text. Line endings and a byte order mark are kept.
 */
export default function TextViewer({ node, entry, src, capabilities, onSave, readOnlyReason, saveBlockedReason, onDirtyChange, autoFocusEditor = false }: ViewerProps) {
  const hostRef = useRef<HTMLDivElement>(null)
  const rootRef = useRef<HTMLDivElement>(null)
  const viewRef = useRef<EditorView | null>(null)
  const controllerRef = useRef<Controller | null>(null)
  const [phase, setPhase] = useState<Phase>({ kind: 'loading' })
  const [progress, setProgress] = useState<Progress>(START)
  const [attempt, setAttempt] = useState(0)
  const [wrapOverride, setWrapOverride] = useState<boolean | null>(null)
  const [theme] = useTheme()
  const [dirty, setDirty] = useState(false)
  const [saving, setSaving] = useState(false)
  const [problem, setProblem] = useState<SaveProblem | null>(null)
  const [copied, setCopied] = useState(false)
  const [utf8Ok, setUtf8Ok] = useState(true)
  // What the file looked like when it was last read or saved, for the hub's staleness check.
  const baseline = useRef<SaveBaseline>({ size: entry.size, mtime_ms: entry.mtime_ms })
  // The document as last read or saved; `dirty` means the editor has moved away from it.
  const cleanDoc = useRef<Text | null>(null)
  const bom = useRef(false)

  const language = useMemo(() => matchLanguage(entry.name), [entry.name])
  const wrap = wrapOverride ?? language === null
  const chunkBytes = Math.max(64 * 1024, capabilities.text_chunk_bytes)
  const editInputs = {
    hasSave: onSave !== undefined,
    size: entry.size,
    maxBytes: capabilities.text_edit_max_bytes,
    fullyLoaded: progress.done,
    isText: phase.kind === 'ready',
    validUtf8: utf8Ok,
  }
  const editable = canEdit(editInputs)

  // Latest values the loader needs without re-running it.
  const hasSave = onSave !== undefined
  const live = useRef({ wrap, dark: theme === 'dark', editable, language, hasSave })
  live.current = { wrap, dark: theme === 'dark', editable, language, hasSave }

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
    setUtf8Ok(true)
    setDirty(false)
    setProblem(null)
    cleanDoc.current = null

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
      if (text.includes('\uFFFD')) setUtf8Ok(false)
      if (view && text) {
        view.dispatch({ changes: { from: view.state.doc.length, insert: text } })
        cleanDoc.current = view.state.doc
        setDirty(false)
      }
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
      // The decoder drops a byte order mark from the text; a save puts it back.
      bom.current = first.bytes[0] === 0xef && first.bytes[1] === 0xbb && first.bytes[2] === 0xbf
      if (initial.includes('\uFFFD')) setUtf8Ok(false)
      // Split lines on the file's own separator, so saving gives back the bytes that were loaded.
      const crlf = initial.includes('\r\n')
      const state = EditorState.create({
        doc: initial,
        extensions: [
          EditorState.lineSeparator.of(crlf ? '\r\n' : '\n'),
          EditorView.updateListener.of((u) => {
            if (u.docChanged && cleanDoc.current) setDirty(!u.state.doc.eq(cleanDoc.current))
          }),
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
          editSlot.of(readOnlyExtensions(!live.current.editable, () => void saveRef.current(false))),
          // Not contenteditable while read-only, so it needs a tab stop of its own to take focus and keys.
          EditorView.contentAttributes.of({ 'aria-label': 'File contents', tabindex: '0' }),
        ],
      })
      view = new EditorView({ state, parent: host })
      viewRef.current = view
      cleanDoc.current = view.state.doc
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
          // Nothing to read, but a file that can be saved is an empty page to type on.
          if (live.current.hasSave) begin({ ...first, done: true })
          else setPhase({ kind: 'empty' })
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
      cleanDoc.current = null
    }
  }, [src, chunkBytes, attempt])

  // A file that was just created: the caret goes into the editor as soon as it is on screen, ready
  // to type (it is hidden until the file has loaded, and a hidden element can't take focus).
  const isReady = phase.kind === 'ready'
  useEffect(() => {
    if (isReady && autoFocusEditor) viewRef.current?.focus()
  }, [isReady, autoFocusEditor])

  // Settings that change while the viewer stays open.
  useEffect(() => {
    viewRef.current?.dispatch({ effects: wrapSlot.reconfigure(wrap ? EditorView.lineWrapping : []) })
  }, [wrap])
  useEffect(() => {
    viewRef.current?.dispatch({ effects: themeSlot.reconfigure(editorTheme(theme === 'dark')) })
  }, [theme])
  useEffect(() => {
    viewRef.current?.dispatch({ effects: editSlot.reconfigure(readOnlyExtensions(!editable, () => void saveRef.current(false))) })
  }, [editable])

  // Tell quick look about unsaved edits, so it can ask before closing or moving on; the browser
  // asks before the tab closes.
  useEffect(() => {
    onDirtyChange?.(dirty)
    if (!dirty) return
    const warn = (e: BeforeUnloadEvent) => e.preventDefault()
    window.addEventListener('beforeunload', warn)
    return () => window.removeEventListener('beforeunload', warn)
  }, [dirty, onDirtyChange])
  useEffect(() => () => onDirtyChange?.(false), [onDirtyChange])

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

  /** The editor's text as the file should read: its own line separator, the BOM it came with. */
  const currentText = (): string | null => {
    const view = viewRef.current
    if (!view) return null
    return (bom.current ? BOM : '') + view.state.doc.sliceString(0, view.state.doc.length, view.state.lineBreak)
  }

  const save = async (force: boolean) => {
    const view = viewRef.current
    const text = currentText()
    if (!onSave || !view || text === null || saving || !editable || saveBlockedReason) return
    if (new TextEncoder().encode(text).length > capabilities.text_edit_max_bytes) {
      setProblem({ kind: 'error', message: `This is over the ${formatSize(capabilities.text_edit_max_bytes)} limit for saving from here.` })
      return
    }
    const saved = view.state.doc
    setSaving(true)
    setProblem(null)
    try {
      baseline.current = await onSave(text, baseline.current, { force })
      cleanDoc.current = saved
      const now = viewRef.current
      setDirty(now ? !now.state.doc.eq(saved) : false)
    } catch (e) {
      setProblem(isApiError(e) && e.code === 'stale' ? { kind: 'stale' } : { kind: 'error', message: describeError(e) })
    } finally {
      setSaving(false)
    }
  }
  const saveRef = useRef(save)
  saveRef.current = save

  const discard = () => {
    const view = viewRef.current
    const clean = cleanDoc.current
    if (!view || !clean) return
    view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: clean.sliceString(0, clean.length, view.state.lineBreak) } })
    setDirty(false)
    setProblem(null)
  }

  /** The file changed on disk: forget my edits and read it again. */
  const reload = async () => {
    setSaving(true)
    try {
      const fresh = await statFile(node, entry.path)
      baseline.current = { size: fresh.entry.size, mtime_ms: fresh.entry.mtime_ms }
      setAttempt((n) => n + 1)
    } catch (e) {
      setProblem({ kind: 'error', message: describeError(e) })
    } finally {
      setSaving(false)
    }
  }

  const copyMine = async () => {
    const text = currentText()
    if (text === null) return
    try {
      await navigator.clipboard.writeText(text.startsWith(BOM) ? text.slice(1) : text)
      setCopied(true)
      window.setTimeout(() => setCopied(false), 2000)
    } catch {
      setProblem({ kind: 'error', message: "Couldn't copy to the clipboard. Select the text and copy it yourself." })
    }
  }

  const find = useCallback(() => controllerRef.current?.find(), [])
  const note = readOnlyNote(editInputs, formatSize, readOnlyReason)
  const ready = phase.kind === 'ready'
  const status = progress.done
    ? formatSize(progress.total ?? progress.loaded)
    : `${formatSize(progress.loaded)} of ${progress.total !== null ? formatSize(progress.total) : formatSize(entry.size)} loaded`

  return (
    <div ref={rootRef} className={`text-viewer${editable ? ' is-editable' : ''}`} data-quicklook-content>
      <div className="text-bars">
        <div className="text-bar">
          <div className="text-bar-info">
            {ready && (
              <>
                <span>{language?.name ?? 'Plain text'}</span>
                <span>{status}</span>
                {note && (
                  <span className="text-bar-note" data-testid="text-readonly-note">
                    {note}
                  </span>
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
        {ready && editable && (
          <div className="text-savebar" data-testid="text-savebar">
            <span className="text-savebar-state" aria-live="polite">
              {saving ? 'Saving…' : dirty ? 'Unsaved changes' : 'No changes'}
            </span>
            {saveBlockedReason && (
              <span className="text-bar-note" data-testid="text-save-blocked">
                {saveBlockedReason}
              </span>
            )}
            <Button size="sm" onClick={discard} disabled={!dirty || saving}>
              Discard
            </Button>
            <Button
              size="sm"
              variant="primary"
              onClick={() => void save(false)}
              disabled={!dirty || saving || Boolean(saveBlockedReason)}
              title={saveBlockedReason ?? 'Save (Ctrl/Cmd+S)'}
            >
              {saving && <Spinner label="Saving" />}
              Save
            </Button>
          </div>
        )}
      </div>
      {problem?.kind === 'stale' && (
        <div className="text-alert" role="alert" data-testid="text-stale">
          <p>This file changed on disk after you opened it.</p>
          <div className="text-alert-actions">
            <Button size="sm" variant="danger" onClick={() => void save(true)} disabled={saving}>
              Overwrite
            </Button>
            <Button size="sm" onClick={() => void reload()} disabled={saving}>
              Reload from disk
            </Button>
            <Button size="sm" onClick={() => void copyMine()}>
              {copied ? 'Copied' : 'Copy my text'}
            </Button>
          </div>
        </div>
      )}
      {problem?.kind === 'error' && (
        <div className="text-alert" role="alert" data-testid="text-save-error">
          <p>Couldn't save: {problem.message}</p>
        </div>
      )}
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
 * Read-only unless the viewer is in edit mode. A read-only view isn't contenteditable at all
 * (no caret, no on-screen keyboard on a phone); selecting and copying still work. Editing adds
 * undo history and Ctrl/Cmd+S.
 */
function readOnlyExtensions(readOnly: boolean, onSaveKey: () => void = () => undefined) {
  if (readOnly) return [EditorState.readOnly.of(true), EditorView.editable.of(false)]
  return [
    EditorState.readOnly.of(false),
    EditorView.editable.of(true),
    history(),
    keymap.of([
      {
        key: 'Mod-s',
        preventDefault: true,
        run: () => {
          onSaveKey()
          return true
        },
      },
      ...editKeymap,
    ]),
  ]
}
