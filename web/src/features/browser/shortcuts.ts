/** Keyboard shortcuts for file management, as a pure mapping so it can be tested without a DOM. */

export type FileShortcut = 'rename' | 'trash' | 'copy' | 'cut' | 'paste' | 'newFolder' | 'download' | 'star'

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
 * What a key press asks for: F2 renames; S stars or unstars; Delete (and Cmd+Backspace on macOS) trashes; Cmd/Ctrl
 * with C, X or V copies, cuts or pastes; Cmd/Ctrl+Enter downloads; Cmd/Ctrl+Shift+N makes a
 * folder. Anything else is null.
 */
export function fileShortcut(e: KeyLike, apple: boolean): FileShortcut | null {
  const mod = e.ctrlKey || e.metaKey
  if (e.altKey) return null
  if (!mod) {
    if (e.key === 'F2' && !e.shiftKey) return 'rename'
    if (e.key === 'Delete' && !e.shiftKey) return 'trash'
    if ((e.key === 's' || e.key === 'S') && !e.shiftKey) return 'star'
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

/** Shortcuts of the whole folder view (they work wherever focus is, as long as it isn't in a text field). */
export type BrowserShortcut = 'toggleHidden' | 'goToFolder'

/**
 * Cmd+Shift+. (Ctrl+Shift+. elsewhere) shows or hides hidden files, Cmd/Ctrl+Shift+G opens "Go to
 * folder". Shift changes what the period key reports on some layouts ("." becomes ">", and others
 * differ), so the physical key counts too. Cmd on Apple platforms, Ctrl elsewhere; the other one
 * is left alone.
 */
export function browserShortcut(e: KeyLike & { code?: string }, apple: boolean): BrowserShortcut | null {
  const mod = apple ? e.metaKey && !e.ctrlKey : e.ctrlKey && !e.metaKey
  if (!mod || !e.shiftKey || e.altKey) return null
  if (e.key === '.' || e.key === '>' || e.code === 'Period') return 'toggleHidden'
  if (e.key.toLowerCase() === 'g' || e.code === 'KeyG') return 'goToFolder'
  return null
}

/** "⌘" on Apple platforms, "Ctrl+" elsewhere, for button titles. */
export function modLabel(apple = isApplePlatform()): string {
  return apple ? '⌘' : 'Ctrl+'
}

/** The shortcut as shown in a menu: "⌘⇧." or "Ctrl+Shift+.". */
export function shortcutLabel(shortcut: BrowserShortcut, apple = isApplePlatform()): string {
  const key = shortcut === 'toggleHidden' ? '.' : 'G'
  return apple ? `⌘⇧${key}` : `Ctrl+Shift+${key}`
}
