/** The browser find shortcut: Ctrl/Cmd+F with no other modifier. */
export function isFindShortcut(e: KeyboardEvent): boolean {
  return (e.ctrlKey || e.metaKey) && !e.altKey && !e.shiftKey && e.key.toLowerCase() === 'f'
}

/**
 * Whether a viewer should take Ctrl/Cmd+F for its own find. Yes when focus is nowhere in
 * particular, inside the viewer, or still in the file list (quick look opens with the list focused,
 * and the browser's find can't see text the viewer hasn't rendered). No when it's in some other
 * field, the toolbar say, where the browser's find is what the person wants.
 */
export function viewerOwnsFind(root: Element | null, active: Element | null): boolean {
  if (!root) return false
  if (!active || active === document.body) return true
  return root.contains(active) || active.closest('[data-focus-scope="files"]') !== null
}
