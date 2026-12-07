import { ChevronLeft, ChevronRight, Download, ExternalLink, Eye, Info, MoreVertical, X } from 'lucide-react'
import { useCallback, useEffect, useRef, useState, type MouseEvent } from 'react'
import { rawHref } from '../../api/urls'
import { parentPath } from '../../app/paths'
import { registerUnsavedEdit } from '../../app/unsaved'
import { usePhone } from '../../ui/hooks'
import type { FileEntry } from '../../proto/generated'
import { CategoryIcon } from '../browser/icons'
import { EntryMenu } from '../browser/EntryMenu'
import type { EntryAction, EntryMenuItem } from '../browser/entryMenu'
import { DetailsPane, DetailsSheet } from '../browser/lazyDetails'
import { notifyFolderChanged } from '../fileops/changes'
import { useConfirm } from '../fileops/FileOpsProvider'
import { writeBlockReason } from '../fileops/permissions'
import { recordRecent } from '../library/api'
import { useNodes } from '../nodes/nodes'
import { usePreviewCapabilities } from './capabilities'
import { PreviewBody } from './PreviewBody'
import { saveText } from './saveText'
import type { ViewerProps } from './types'
import { viewerShortcut } from '../browser/shortcuts'
import { useInertBackground } from './useInertBackground'
import { useSwipe } from './useSwipe'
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

/** The Details side panel stays open (or closed) from one file, and one opening, to the next. */
let detailsWanted = false

interface Props {
  node: string
  /** The file to show, or null while it is being looked up (or after it went away). */
  entry: FileEntry | null
  /** The node is offline. */
  disabled: boolean
  canPrev: boolean
  canNext: boolean
  onStep: (delta: -1 | 1) => void
  onClose: () => void
  /**
   * Filled with a function that runs an action after asking to discard unsaved edits (if any), for
   * the file list's own ways of leaving the file (clicks and shortcuts there).
   */
  guardRef?: { current: ((action: () => void) => void) | null }
  /** The file was just created: its editor takes the keyboard when it opens. */
  autoFocusEditor?: boolean
  /** The "⋯" menu: the same actions as the file's row. Left out: no menu button. */
  menuItems?: readonly EntryMenuItem[]
  onMenuAction?: (entry: FileEntry, action: EntryAction) => void
  /** The file is gone from the list it was opened from (and has no unsaved edits): the owner of the list closes the viewer. */
  onGone?: () => void
}

/** "Node is offline." -> "node is offline", for the middle of a sentence. */
function phrase(reason: string): string {
  const trimmed = reason.replace(/\.$/, '')
  return /^[A-Z][a-z]/.test(trimmed) ? trimmed.charAt(0).toLowerCase() + trimmed.slice(1) : trimmed
}

/**
 * While an on-screen keyboard is up the visual viewport is shorter than the layout viewport (and can
 * be scrolled down). Keeps the viewer's box on the visible part, so the top bar and a viewer's own
 * bars (the editor's save bar) stay above the keyboard. Sets `--ql-top` and `--ql-height` on the
 * element; both are unset when nothing covers the page.
 */
function useVisibleViewport(ref: { current: HTMLElement | null }) {
  useEffect(() => {
    const el = ref.current
    const vv = window.visualViewport
    if (!el || !vv) return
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
  }, [ref])
}

/**
 * The quick look viewer: a large pop-over over the whole window (a full-screen page on a phone),
 * the way Google Drive opens a file. A top bar (close, the file's name and place, download, Details,
 * the actions menu), the content large in the middle, arrows to the neighbors on the sides, and an
 * optional Details panel beside the content. It is modal: focus moves in, Tab stays inside, and
 * Escape or Space close it and give the keyboard back to where it was. Arrows and Space inside a
 * viewer that uses them itself (the editor, the PDF reader, a player; marked
 * `data-quicklook-content`) stay with it.
 */
export function QuickLook({
  node,
  entry,
  disabled,
  canPrev,
  canNext,
  onStep: step,
  onClose: close,
  guardRef,
  autoFocusEditor = false,
  menuItems,
  onMenuAction,
  onGone,
}: Props) {
  const phone = usePhone()
  const { nodes } = useNodes()
  const confirm = useConfirm()
  const caps = usePreviewCapabilities()
  const root = useRef<HTMLElement>(null)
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
  // it stays mounted when the node drops or the file leaves the list (Save is switched off instead).
  const [dirty, setDirty] = useState(false)
  const [editing, setEditing] = useState<FileEntry | null>(null)
  if (dirty && editing === null && savedEntry) setEditing(savedEntry)
  else if (!dirty && editing !== null) setEditing(null)
  const viewEntry = editing && (entry === null || editing.path === entry.path) ? editing : savedEntry
  const shown = viewEntry ?? entry
  const isFile = shown?.kind === 'file'
  const info = usePreviewInfo(node, viewEntry, isFile && (!disabled || dirty))

  const onDirtyChange = useCallback((value: boolean) => setDirty(value), [])
  // Anything that navigates away (links, the back button, file operations on this file) asks first.
  const editingPath = editing?.path ?? null
  const editingName = editing?.name ?? null
  useEffect(() => {
    if (editingPath === null || editingName === null) return
    return registerUnsavedEdit({ node, path: editingPath, name: editingName })
  }, [node, editingPath, editingName])
  const entryName = shown?.name ?? 'this file'
  const guard = useCallback(
    /** Runs `action` after asking to discard unsaved edits (if any); resolves false when that was refused. */
    async (action: () => void): Promise<boolean> => {
      if (dirty) {
        const ok = await confirm({
          title: 'Discard unsaved changes?',
          body: `Your edits to ${entryName} haven't been saved.`,
          confirmLabel: 'Discard changes',
          danger: true,
        })
        if (!ok) return false
      }
      action()
      return true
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
  // Swiping on a touch screen: the same steps and the same guard.
  const card = useRef<HTMLDivElement>(null)
  useSwipe({ root, card, canPrev, canNext, step: (delta) => guard(() => step(delta)), close: () => guard(close) })

  // The file left its list (trashed, moved away, renamed): nothing to show, unless it holds typing.
  const gone = useRef(onGone)
  useEffect(() => {
    gone.current = onGone
  })
  useEffect(() => {
    if (entry === null && !dirty) gone.current?.()
  }, [entry, dirty])

  // Saving a quick edit: the hub refuses when the file changed on disk since it was loaded.
  const entryPath = shown?.path ?? null
  const summary = nodes.find((n) => n.name === node)
  const blocked = isFile && entryPath !== null ? (writeBlockReason(summary, entryPath) ?? (disabled ? 'This node is offline.' : null)) : null
  const writable = isFile && entryPath !== null && blocked === null
  // Typing has started: the editor keeps its text and its Save button even if saving becomes impossible.
  const canSave = writable || (dirty && shown?.kind === 'file' && entryPath !== null)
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

  // Modal: focus moves in (the editor of a new file takes it itself) and goes back to where it was on close.
  useEffect(() => {
    const previous = document.activeElement as HTMLElement | null
    if (!autoFocusEditor) root.current?.focus({ preventScroll: true })
    return () => {
      // The owner of the list moves focus to the current file's row as it closes the viewer (stepping
      // changed the file); only fall back to where the keyboard was when nothing else took it.
      const active = document.activeElement
      const inFiles = active instanceof Element && active.closest('[data-focus-scope="files"]') !== null
      if (!inFiles && previous?.isConnected) previous.focus?.({ preventScroll: true })
    }
    // Only when the viewer opens; a later `autoFocusEditor` change must not steal focus again.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

  useVisibleViewport(root)
  useInertBackground(root)

  // The keyboard. A window listener, not a handler on the element, so keys still work when focus
  // fell to the page (a button that just turned disabled). Keys that start in another dialog or a
  // menu (portaled out of the viewer) are theirs.
  const keys = useRef<(e: KeyboardEvent) => void>(() => undefined)
  useEffect(() => {
    keys.current = (e) => {
      if (e.defaultPrevented) return
      // A key that picks a candidate in an input method editor (Escape cancels it) isn't ours.
      if (e.isComposing || e.keyCode === 229) return
      const el = root.current
      if (!el) return
      const target = e.target instanceof Element ? e.target : null
      const inside = target !== null && el.contains(target)
      const lost = target === null || target === document.body || target === document.documentElement
      if (!inside && !lost) return
      const action = viewerShortcut(e)
      if (action === 'close' && e.key === 'Escape') {
        // A viewer that used Escape itself (closing its search box, say) has already prevented it.
        e.preventDefault()
        onClose()
        return
      }
      if (e.key === 'Tab') {
        const items = [...el.querySelectorAll<HTMLElement>(FOCUSABLE)]
        const first = items[0]
        const last = items[items.length - 1]
        if (!first || !last) return
        const active = document.activeElement
        if (e.shiftKey && (active === first || active === el || lost)) {
          e.preventDefault()
          last.focus()
        } else if (!e.shiftKey && (active === last || lost)) {
          e.preventDefault()
          first.focus()
        }
        return
      }
      if (e.ctrlKey || e.metaKey || e.altKey || e.shiftKey) return
      if (isEditable(target) || target?.closest(CONTENT_SELECTOR)) return
      if (action === 'prev') {
        e.preventDefault()
        if (canPrev) onStep(-1)
      } else if (action === 'next') {
        e.preventDefault()
        if (canNext) onStep(1)
      } else if (action === 'close' && !target?.closest('button, a[href], summary, [role="menuitem"]')) {
        // Space.
        e.preventDefault()
        if (!e.repeat) onClose()
      }
    }
  })
  useEffect(() => {
    const handler = (e: KeyboardEvent) => keys.current(e)
    window.addEventListener('keydown', handler)
    return () => window.removeEventListener('keydown', handler)
  }, [])

  // A click on the empty space around the content (the backdrop) closes it, unless typing would be
  // lost: then nothing happens. A drag that starts on the content and ends outside isn't a click on it.
  const pressedBackdrop = useRef(false)
  const isBackdrop = (e: MouseEvent) => e.target instanceof HTMLElement && e.target.hasAttribute('data-backdrop')
  const onStageMouseDown = (e: MouseEvent) => {
    pressedBackdrop.current = isBackdrop(e)
  }
  const onStageClick = (e: MouseEvent) => {
    const started = pressedBackdrop.current
    pressedBackdrop.current = false
    if (!started || !isBackdrop(e) || dirty) return
    onClose()
  }

  const [details, setDetails] = useState(detailsWanted)
  const [sheet, setSheet] = useState(false)
  const [menuAnchor, setMenuAnchor] = useState<HTMLElement | null>(null)
  const toggleDetails = () => {
    detailsWanted = !details
    setDetails(!details)
  }

  const name = shown?.name ?? 'Opening…'
  const offline = disabled
  const infoKind = info.status === 'ready' ? info.info.kind : null
  const download =
    shown && !offline && shown.kind === 'file' ? { href: rawHref(node, shown.path, { download: true }), name: shown.name, label: 'Download' } : null
  const openRaw = shown && !offline && shown.kind === 'file' && infoKind !== null && canOpenRaw(infoKind)
  const folder = shown ? parentPath(shown.path) : null

  // A phone has no room for the Details panel beside the content: its menu opens the sheet instead.
  const base = menuItems ?? []
  const detailsItem: EntryMenuItem = { action: 'details', label: 'Details', reason: null, testId: 'action-details' }
  const items: readonly EntryMenuItem[] =
    phone && shown
      ? base.some((i) => i.action === 'download')
        ? base.flatMap((i) => (i.action === 'download' ? [i, detailsItem] : [i]))
        : [detailsItem, ...base]
      : base
  const onMenuSelect = (action: EntryAction) => {
    if (action === 'details') setSheet(true)
    else if (shown) onMenuAction?.(shown, action)
  }

  const prev = (
    <button type="button" className="icon-btn ql-arrow is-prev" aria-label="Previous file" title="Previous (←)" disabled={!canPrev} onClick={() => onStep(-1)} data-testid="quicklook-prev">
      <ChevronLeft size={phone ? 18 : 22} aria-hidden="true" />
    </button>
  )
  const next = (
    <button type="button" className="icon-btn ql-arrow is-next" aria-label="Next file" title="Next (→)" disabled={!canNext} onClick={() => onStep(1)} data-testid="quicklook-next">
      <ChevronRight size={phone ? 18 : 22} aria-hidden="true" />
    </button>
  )

  return (
    <section
      ref={root}
      className={`ql${phone ? ' is-phone' : ''}`}
      role="dialog"
      aria-modal="true"
      aria-label={shown ? `Quick look: ${shown.name}` : 'Quick look'}
      tabIndex={-1}
      data-testid="quicklook"
    >
      <header className="ql-head">
        <button type="button" className="icon-btn" aria-label="Close quick look" title="Close (Esc)" onClick={onClose} data-testid="quicklook-close">
          <X size={20} aria-hidden="true" />
        </button>
        <span className="ql-title">
          {shown ? <CategoryIcon category={shown.category} size={20} /> : <Eye size={20} aria-hidden="true" />}
          <span className="ql-titles">
            <span className="ql-name" title={name} data-testid="quicklook-name">
              {name}
            </span>
            {folder !== null && (
              <span className="ql-where" title={`${node}:${folder}`} data-testid="quicklook-where">
                {node} · {folder}
              </span>
            )}
          </span>
        </span>
        <span className="ql-actions">
          {phone && (
            <>
              {prev}
              {next}
            </>
          )}
          {!phone && download && (
            <a className="icon-btn" href={download.href} download={download.name} aria-label={download.label} title={download.label} data-testid="quicklook-download">
              <Download size={19} aria-hidden="true" />
            </a>
          )}
          {!phone && openRaw && shown && (
            <a className="icon-btn" href={rawHref(node, shown.path)} target="_blank" rel="noopener noreferrer" aria-label="Open in a new tab" title="Open in a new tab" data-testid="quicklook-open-raw">
              <ExternalLink size={19} aria-hidden="true" />
            </a>
          )}
          {!phone && summary && (
            <button
              type="button"
              className="icon-btn"
              aria-label="Details"
              aria-pressed={details}
              title="Details"
              onClick={toggleDetails}
              data-testid="viewer-details-toggle"
            >
              <Info size={19} aria-hidden="true" />
            </button>
          )}
          {items.length > 0 && shown && (
            <button
              type="button"
              className="icon-btn"
              aria-label="More actions"
              aria-haspopup="menu"
              aria-expanded={menuAnchor !== null}
              title="More actions"
              onClick={(e) => setMenuAnchor(e.currentTarget)}
              data-testid="quicklook-menu"
            >
              <MoreVertical size={19} aria-hidden="true" />
            </button>
          )}
        </span>
      </header>
      <div className="ql-main">
        <div className="ql-stage" data-backdrop="" onMouseDown={onStageMouseDown} onClick={onStageClick}>
          <div className="ql-card" ref={card}>
            {shown ? (
              <PreviewBody
                node={node}
                entry={shown}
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
              <div className="ql-center muted">Opening the file…</div>
            )}
          </div>
          {!phone && (
            <>
              {prev}
              {next}
            </>
          )}
        </div>
        {!phone && details && summary && shown && (
          <div className="ql-details" data-testid="viewer-details">
            <DetailsPane variant="viewer" node={summary} folder={folder ?? '/'} selection={[shown]} revision={`${entry?.size ?? shown.size}-${entry?.mtime_ms ?? shown.mtime_ms ?? 0}`} onClose={toggleDetails} />
          </div>
        )}
      </div>
      {menuAnchor && shown && (
        <EntryMenu
          name={shown.name}
          anchor={menuAnchor}
          items={items}
          onSelect={onMenuSelect}
          onClose={() => setMenuAnchor(null)}
          restoreFocus={() => root.current?.focus({ preventScroll: true })}
        />
      )}
      {sheet && summary && shown && <DetailsSheet node={summary} entry={shown} onClose={() => setSheet(false)} />}
    </section>
  )
}
