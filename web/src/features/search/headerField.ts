import { PHONE_QUERY } from '../../ui/hooks'

/**
 * The header search field on screen, if any. `SearchProvider` owns Cmd/Ctrl+K: on a desktop that
 * shows the field it focuses the field, and everywhere else (phones, or no header) it opens the
 * palette. The field registers itself here so the provider needs none of its code.
 */
let field: HTMLInputElement | null = null

/** Registers the field (and unregisters it with `null`). Returns a function that does the latter. */
export function registerHeaderField(el: HTMLInputElement | null): () => void {
  field = el
  return () => {
    if (field === el) field = null
  }
}

/** Focuses and selects the header field. False when there is none to use (a phone, or hidden). */
export function focusHeaderField(): boolean {
  const el = field
  if (!el || !el.isConnected) return false
  if (window.matchMedia?.(PHONE_QUERY).matches) return false
  // `display: none` anywhere above it leaves no boxes.
  if (el.getClientRects().length === 0) return false
  el.focus()
  el.select()
  return true
}
