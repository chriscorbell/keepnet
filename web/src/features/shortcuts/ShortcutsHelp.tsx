import { lazy, Suspense, useEffect, useState } from 'react'
import { helpShortcut, isApplePlatform } from '../browser/shortcuts'

// The dialog (and its table of rows) loads on first use; the initial bundle only carries the listener.
const ShortcutsDialog = lazy(() => import('./ShortcutsDialog'))

const OPEN_EVENT = 'keepnet:shortcuts-help'

/** Opens the keyboard shortcuts dialog (from the account menu, say). */
export function openShortcutsHelp(): void {
  window.dispatchEvent(new Event(OPEN_EVENT))
}

/** A text field, an editor (CodeMirror's content is contenteditable) or anything else that types: `?` is a character there, not a shortcut. */
export function isTypingTarget(el: Element | null): boolean {
  if (!(el instanceof HTMLElement)) return false
  return el.isContentEditable || el.closest('input, textarea, select, [contenteditable=""], [contenteditable="true"]') !== null
}

/** Another modal (a dialog, a confirmation) or a menu has the keyboard; the viewer doesn't count, its keys are listed here. */
function otherModalOpen(): boolean {
  return document.querySelector('[aria-modal="true"]:not([data-testid="quicklook"]), [role="menu"]') !== null
}

/**
 * Mounted once in the app shell. `?` and Cmd/Ctrl+/ open the keyboard shortcuts dialog, except
 * while typing. Escape (or the backdrop) closes it.
 */
export function ShortcutsHelp() {
  const [open, setOpen] = useState(false)

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.defaultPrevented || e.isComposing || e.keyCode === 229 || e.repeat) return
      if (!helpShortcut(e, isApplePlatform())) return
      if (isTypingTarget(e.target instanceof Element ? e.target : null) || otherModalOpen()) return
      e.preventDefault()
      setOpen(true)
    }
    const onOpen = () => setOpen(true)
    // The capture phase, so the help key is ours before any bubbling handler (the folder view's
    // type-to-select takes `?` as a letter) sees it, whatever order the listeners were added in.
    // preventDefault is what makes the others stand down: they all skip a handled key.
    window.addEventListener('keydown', onKey, true)
    window.addEventListener(OPEN_EVENT, onOpen)
    return () => {
      window.removeEventListener('keydown', onKey, true)
      window.removeEventListener(OPEN_EVENT, onOpen)
    }
  }, [])

  if (!open) return null
  return (
    <Suspense fallback={null}>
      <ShortcutsDialog onClose={() => setOpen(false)} />
    </Suspense>
  )
}
