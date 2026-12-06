import { ChevronLeft, ChevronRight, Download, ExternalLink, Eye, X } from 'lucide-react'
import { useCallback, useEffect, useRef, useState, type KeyboardEvent } from 'react'
import { rawHref, zipHref } from '../../api/urls'
import { parentPath } from '../../app/paths'
import { registerUnsavedEdit } from '../../app/unsaved'
import { PHONE_QUERY, useMediaQuery } from '../../ui/hooks'
import type { FileEntry } from '../../proto/generated'
import { CategoryIcon } from '../browser/icons'
import { notifyFolderChanged } from '../fileops/changes'
import { useConfirm } from '../fileops/FileOpsProvider'
import { writeBlockReason } from '../fileops/permissions'
import { recordRecent } from '../library/api'
import { useNodes } from '../nodes/nodes'
import { usePreviewCapabilities } from './capabilities'
import { PreviewBody } from './PreviewBody'
import { saveText } from './saveText'
import type { ViewerProps } from './types'
import { usePreviewInfo } from './usePreviewInfo'
import { canOpenRaw } from './viewerChoice'
import './preview.css'

const FOCUSABLE =
  'a[href], button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])'

/** Elements that use arrows, Space and Escape for themselves. */
export const CONTENT_SELECTOR = '[data-quicklook-content]'

function isEditable(el: Element | null): boolean {
  if (!(el instanceof HTMLElement)) return false
  return el.isContentEditable || el.tagName === 'INPUT' || el.tagName === 'TEXTAREA' || el.tagName === 'SELECT'
}

interface Props {
  node: string
  /** The entry under the keyboard cursor, or null when there isn't one. */
  entry: FileEntry | null
  /** The node is offline. */
  disabled: boolean
  canPrev: boolean
  canNext: boolean
  onStep: (delta: -1 | 1) => void
  onClose: () => void
  /**
   * Filled with a function that runs an action after asking to discard unsaved edits (if any), for
   * the file list's own ways of leaving the file (arrow keys, clicks, Escape and Space there).
   */
  guardRef?: { current: ((action: () => void) => void) | null }
  /** The file was just created: its editor takes the keyboard when it opens. */
  autoFocusEditor?: boolean
}

/**
 * The quick look panel. On a desktop it sits beside the file list and follows the cursor; on a
 * phone it covers the screen. The file list keeps keyboard focus on a desktop, so arrows keep
 * moving through files; focus inside a viewer (marked `data-quicklook-content`) keeps its own keys.
 */
/** "Node is offline." -> "node is offline", for the middle of a sentence. */
function phrase(reason: string): string {
  const trimmed = reason.replace(/\.$/, '')
  return /^[A-Z][a-z]/.test(trimmed) ? trimmed.charAt(0).toLowerCase() + trimmed.slice(1) : trimmed
}

/** A touch phone turned sideways is wider than the phone breakpoint but just as short: it gets the full-screen layout too. */
export const OVERLAY_QUERY = `${PHONE_QUERY}, (pointer: coarse) and (max-height: 500px)`

/**
 * While an on-screen keyboard is up the visual viewport is shorter than the layout viewport (and can
 * be scrolled down). Keeps the overlay's box on the visible part, so the header and a viewer's own
 * bars (the editor's save bar) stay above the keyboard. Sets `--ql-top` and `--ql-height` on the
 * element; both are unset when nothing covers the page.
 */
function useVisibleViewport(ref: { current: HTMLElement | null }, active: boolean) {
  useEffect(() => {
    const el = ref.current
    const vv = window.visualViewport
    if (!active || !el || !vv) return
    const apply = () => {
      if (vv.scale <= 1.01 && window.innerHeight - vv.height > 80) {
        el.style.setProperty('--ql-top', `${Math.max(0, vv.offsetTop)}px`)
        el.style.setProperty('--ql-height', `${vv.height}px`)
        el.style.setProperty('--ql-pad-bottom', '0px')
      } else {
        el.style.removeProperty('--ql-top')
        el.style.removeProperty('--ql-height')
        el.style.removeProperty('--ql-pad-bottom')
      }
    }
    apply()
    vv.addEventListener('resize', apply)
    vv.addEventListener('scroll', apply)
    return () => {
      vv.removeEventListener('resize', apply)
      vv.removeEventListener('scroll', apply)
      el.style.removeProperty('--ql-top')
      el.style.removeProperty('--ql-height')
      el.style.removeProperty('--ql-pad-bottom')
    }
  }, [ref, active])
}

export function QuickLook({ node, entry, disabled, canPrev, canNext, onStep: step, onClose: close, guardRef, autoFocusEditor = false }: Props) {
  const phone = useMediaQuery(OVERLAY_QUERY)
  const { nodes } = useNodes()
  const confirm = useConfirm()
  const caps = usePreviewCapabilities()
  const root = useRef<HTMLElement>(null)
  const isFile = entry?.kind === 'file'
  // After a quick-edit save the folder reloads and this file's size and mtime change. That's our own
  // write, not a change on disk, so the viewer keeps the entry it opened with (no re-fetch, no
  // remount that would drop the cursor and anything typed since).
  const [saved, setSaved] = useState<{ original: FileEntry; size: number; mtime_ms?: number } | null>(null)
  const savedEntry =
    entry && saved && saved.original.path === entry.path && saved.size === entry.size && (saved.mtime_ms ?? 0) === (entry.mtime_ms ?? 0)
      ? saved.original
      : entry
  // Unsaved edits in the text viewer: closing or moving on asks first. While they exist the viewer
  // keeps the file it opened (a reload that changes its size or time must not remount the editor and
  // lose the text; a save then gets the hub's `stale` answer and the editor offers the way out), and
  // it stays mounted when the node drops (Save is switched off instead).
  const [dirty, setDirty] = useState(false)
  const [editing, setEditing] = useState<FileEntry | null>(null)
  if (dirty && editing === null && savedEntry) setEditing(savedEntry)
  else if (!dirty && editing !== null) setEditing(null)
  const viewEntry = editing && entry && editing.path === entry.path ? editing : savedEntry
  const info = usePreviewInfo(node, viewEntry, isFile && (!disabled || dirty))

  const onDirtyChange = useCallback((value: boolean) => setDirty(value), [])
  // Anything that navigates away (links, the back button, file operations on this file) asks first.
  const editingPath = editing?.path ?? null
  const editingName = editing?.name ?? null
  useEffect(() => {
    if (editingPath === null || editingName === null) return
    return registerUnsavedEdit({ node, path: editingPath, name: editingName })
  }, [node, editingPath, editingName])
  const entryName = entry?.name ?? 'this file'
  const guard = useCallback(
    async (action: () => void) => {
      if (dirty) {
        const ok = await confirm({
          title: 'Discard unsaved changes?',
          body: `Your edits to ${entryName} haven't been saved.`,
          confirmLabel: 'Discard changes',
          danger: true,
        })
        if (!ok) return
      }
      action()
    },
    [confirm, entryName, dirty],
  )
  useEffect(() => {
    if (!guardRef) return
    guardRef.current = (action) => void guard(action)
    return () => {
      guardRef.current = null
    }
  }, [guardRef, guard])
  const onClose = () => void guard(close)
  const onStep = (delta: -1 | 1) => void guard(() => step(delta))

  // Saving a quick edit: the hub refuses when the file changed on disk since it was loaded.
  const entryPath = entry?.path ?? null
  const summary = nodes.find((n) => n.name === node)
  const blocked = isFile && entryPath !== null ? (writeBlockReason(summary, entryPath) ?? (disabled ? 'This node is offline.' : null)) : null
  const writable = isFile && entryPath !== null && blocked === null
  // Typing has started: the editor keeps its text and its Save button even if saving becomes impossible.
  const canSave = writable || (dirty && isFile && entryPath !== null)
  const onSave = useCallback<NonNullable<ViewerProps['onSave']>>(
    async (text, baseline, opts) => {
      if (entryPath === null) throw new Error('Nothing to save.')
      const result = await saveText(node, entryPath, text, baseline, opts)
      if (viewEntry) setSaved({ original: viewEntry, size: result.size, mtime_ms: result.mtime_ms })
      notifyFolderChanged(node, parentPath(entryPath))
      return result
    },
    [node, entryPath, viewEntry],
  )

  // A file that is actually shown counts as recent (not every file the cursor flies past).
  const shownPath = info.status === 'ready' ? entryPath : null
  useEffect(() => {
    if (shownPath !== null) recordRecent(node, shownPath, 'previewed')
  }, [node, shownPath])

  // A full-screen overlay is modal: focus moves in, and goes back to where it was on close.
  useEffect(() => {
    if (!phone) return
    const previous = document.activeElement as HTMLElement | null
    root.current?.focus({ preventScroll: true })
    return () => previous?.focus?.({ preventScroll: true })
  }, [phone])

  useVisibleViewport(root, phone)

  const onKeyDown = (e: KeyboardEvent<HTMLElement>) => {
    if (e.defaultPrevented) return
    const target = e.target instanceof Element ? e.target : null
    if (e.key === 'Escape') {
      // A viewer that used Escape itself (closing its search box, say) has already prevented it.
      e.preventDefault()
      onClose()
      return
    }
    if (phone && e.key === 'Tab' && root.current) {
      const items = [...root.current.querySelectorAll<HTMLElement>(FOCUSABLE)]
      const first = items[0]
      const last = items[items.length - 1]
      if (!first || !last) return
      if (e.shiftKey && (document.activeElement === first || document.activeElement === root.current)) {
        e.preventDefault()
        last.focus()
      } else if (!e.shiftKey && document.activeElement === last) {
        e.preventDefault()
        first.focus()
      }
      return
    }
    if (e.ctrlKey || e.metaKey || e.altKey || e.shiftKey) return
    if (isEditable(target) || target?.closest(CONTENT_SELECTOR)) return
    // Arrow keys while focus sits on the panel itself (or its header): go to the neighbor.
    if (e.key === 'ArrowLeft' || e.key === 'ArrowUp') {
      e.preventDefault()
      if (canPrev) onStep(-1)
    } else if (e.key === 'ArrowRight' || e.key === 'ArrowDown') {
      e.preventDefault()
      if (canNext) onStep(1)
    }
  }

  const name = entry?.name ?? 'Nothing selected'
  const offline = disabled
  const infoKind = info.status === 'ready' ? info.info.kind : null
  const download =
    entry && !offline && entry.kind !== 'other'
      ? entry.kind === 'dir'
        ? { href: zipHref(node, [entry.path], `${entry.name}.zip`), name: `${entry.name}.zip`, label: 'Download as zip' }
        : { href: rawHref(node, entry.path, { download: true }), name: entry.name, label: 'Download' }
      : null
  const openRaw = entry && !offline && entry.kind === 'file' && infoKind !== null && canOpenRaw(infoKind)

  const label = entry ? `Quick look: ${entry.name}` : 'Quick look'
  const common = {
    ref: root as React.Ref<never>,
    className: `ql ${phone ? 'is-overlay' : 'is-panel'}`,
    'aria-label': label,
    tabIndex: -1,
    onKeyDown,
    'data-testid': 'quicklook',
  }

  const content = (
    <>
      <header className="ql-head">
        <span className="ql-title">
          {entry ? <CategoryIcon category={entry.category} size={18} /> : <Eye size={18} aria-hidden="true" />}
          <span className="ql-name" title={name} data-testid="quicklook-name">
            {name}
          </span>
        </span>
        <span className="ql-actions">
          <button type="button" className="icon-btn" aria-label="Previous file" title="Previous (←)" disabled={!canPrev} onClick={() => onStep(-1)} data-testid="quicklook-prev">
            <ChevronLeft size={18} aria-hidden="true" />
          </button>
          <button type="button" className="icon-btn" aria-label="Next file" title="Next (→)" disabled={!canNext} onClick={() => onStep(1)} data-testid="quicklook-next">
            <ChevronRight size={18} aria-hidden="true" />
          </button>
          {download && (
            <a className="icon-btn" href={download.href} download={download.name} aria-label={download.label} title={download.label} data-testid="quicklook-download">
              <Download size={17} aria-hidden="true" />
            </a>
          )}
          {openRaw && entry && (
            <a className="icon-btn" href={rawHref(node, entry.path)} target="_blank" rel="noopener noreferrer" aria-label="Open in a new tab" title="Open in a new tab" data-testid="quicklook-open-raw">
              <ExternalLink size={17} aria-hidden="true" />
            </a>
          )}
          <button type="button" className="icon-btn" aria-label="Close quick look" title="Close (Esc)" onClick={onClose} data-testid="quicklook-close">
            <X size={18} aria-hidden="true" />
          </button>
        </span>
      </header>
      <div className="ql-body">
        {entry ? (
          <PreviewBody
            node={node}
            entry={viewEntry ?? entry}
            info={info}
            capabilities={caps}
            offline={offline}
            onSave={canSave ? onSave : undefined}
            readOnlyReason={blocked ? phrase(blocked) : null}
            saveBlockedReason={dirty ? blocked : null}
            keepViewer={dirty}
            onDirtyChange={onDirtyChange}
            autoFocusEditor={autoFocusEditor}
          />
        ) : (
          <div className="ql-center muted">Select a file to preview it.</div>
        )}
      </div>
    </>
  )

  // A modal dialog on a phone, a complementary region beside the list elsewhere. The list's key
  // handler ignores events inside dialogs, so the overlay handles its own keys above. One element
  // either way: switching (a keyboard making a sideways tablet short, say) must not remount the
  // viewer and lose an edit in progress.
  return (
    <section {...common} role={phone ? 'dialog' : 'complementary'} aria-modal={phone ? true : undefined}>
      {content}
    </section>
  )
}
