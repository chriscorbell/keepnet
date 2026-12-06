import { ChevronLeft, ChevronRight, Download, ExternalLink, Eye, X } from 'lucide-react'
import { useEffect, useRef, type KeyboardEvent } from 'react'
import { rawHref, zipHref } from '../../api/urls'
import { usePhone } from '../../ui/hooks'
import type { FileEntry } from '../../proto/generated'
import { CategoryIcon } from '../browser/icons'
import { usePreviewCapabilities } from './capabilities'
import { PreviewBody } from './PreviewBody'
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
}

/**
 * The quick look panel. On a desktop it sits beside the file list and follows the cursor; on a
 * phone it covers the screen. The file list keeps keyboard focus on a desktop, so arrows keep
 * moving through files; focus inside a viewer (marked `data-quicklook-content`) keeps its own keys.
 */
export function QuickLook({ node, entry, disabled, canPrev, canNext, onStep, onClose }: Props) {
  const phone = usePhone()
  const caps = usePreviewCapabilities()
  const root = useRef<HTMLElement>(null)
  const isFile = entry?.kind === 'file'
  const info = usePreviewInfo(node, entry, isFile && !disabled)

  // A full-screen overlay is modal: focus moves in, and goes back to where it was on close.
  useEffect(() => {
    if (!phone) return
    const previous = document.activeElement as HTMLElement | null
    root.current?.focus({ preventScroll: true })
    return () => previous?.focus?.({ preventScroll: true })
  }, [phone])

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
          <PreviewBody node={node} entry={entry} info={info} capabilities={caps} offline={offline} />
        ) : (
          <div className="ql-center muted">Select a file to preview it.</div>
        )}
      </div>
    </>
  )

  // A modal dialog on a phone, a complementary region beside the list elsewhere. The list's key
  // handler ignores events inside dialogs, so the overlay handles its own keys above.
  return phone ? (
    <div {...common} role="dialog" aria-modal="true">
      {content}
    </div>
  ) : (
    <aside {...common} role="complementary">
      {content}
    </aside>
  )
}
