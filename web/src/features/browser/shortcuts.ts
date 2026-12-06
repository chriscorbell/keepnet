/** Keyboard shortcuts for file management, as a pure mapping so it can be tested without a DOM. */

export type FileShortcut = 'rename' | 'trash' | 'copy' | 'cut' | 'paste' | 'newFolder' | 'download'

interface KeyLike {
  key: string
  ctrlKey: boolean
  metaKey: boolean
  altKey: boolean
  shiftKey: boolean
}

export function isApplePlatform(): boolean {
  const platform = typeof navigator === 'undefined' ? '' : navigator.platform || navigator.userAgent
  return /Mac|iPhone|iPad/i.test(platform)
}

/**
 * What a key press asks for: F2 renames; Delete (and Cmd+Backspace on macOS) trashes; Cmd/Ctrl
 * with C, X or V copies, cuts or pastes; Cmd/Ctrl+Enter downloads; Cmd/Ctrl+Shift+N makes a
 * folder. Anything else is null.
 */
export function fileShortcut(e: KeyLike, apple: boolean): FileShortcut | null {
  const mod = e.ctrlKey || e.metaKey
  if (e.altKey) return null
  if (!mod) {
    if (e.key === 'F2' && !e.shiftKey) return 'rename'
    if (e.key === 'Delete' && !e.shiftKey) return 'trash'
    return null
  }
  const key = e.key.toLowerCase()
  if (e.shiftKey) return key === 'n' ? 'newFolder' : null
  if (apple && e.metaKey && !e.ctrlKey && e.key === 'Backspace') return 'trash'
  if (key === 'c') return 'copy'
  if (key === 'x') return 'cut'
  if (key === 'v') return 'paste'
  if (e.key === 'Enter') return 'download'
  return null
}

/** "⌘" on Apple platforms, "Ctrl+" elsewhere, for button titles. */
export function modLabel(apple = isApplePlatform()): string {
  return apple ? '⌘' : 'Ctrl+'
}
