/**
 * Keyboard shortcuts as one typed table. The handlers (`fileShortcut`, `browserShortcut`,
 * `viewerShortcut`, `searchShortcut`, `helpShortcut`) match keys through it, and the help dialog
 * renders it, so what the dialog lists is what the keys do. Rows marked `descriptive` belong to
 * handlers that live elsewhere (the file list's cursor, selection and type-to-select); a unit test
 * pins them to those handlers' pure functions.
 */

export type FileShortcut = 'rename' | 'trash' | 'copy' | 'cut' | 'paste' | 'newFolder' | 'download' | 'star'

/** Shortcuts of the whole folder view (they work wherever focus is, as long as it isn't in a text field). */
export type BrowserShortcut = 'toggleHidden' | 'goToFolder'

/** What the viewer's keys ask for. */
export type ViewerShortcut = 'close' | 'prev' | 'next'

interface KeyLike {
  key: string
  ctrlKey: boolean
  metaKey: boolean
  altKey: boolean
  shiftKey: boolean
  code?: string
}

export function isApplePlatform(): boolean {
  const platform = typeof navigator === 'undefined' ? '' : navigator.platform || navigator.userAgent
  return /Mac|iPhone|iPad/i.test(platform)
}

export type ShortcutGroup = 'navigation' | 'selection' | 'file' | 'viewer' | 'search'

/** Group headings of the help dialog, in the order they are shown. */
export const SHORTCUT_GROUPS: readonly { id: ShortcutGroup; title: string }[] = [
  { id: 'navigation', title: 'Navigation' },
  { id: 'selection', title: 'Selection' },
  { id: 'file', title: 'File actions' },
  { id: 'viewer', title: 'Viewer' },
  { id: 'search', title: 'Search' },
]

/**
 * One way to press a shortcut.
 * - `mod`: none (no Ctrl or Cmd), `any` (either one), `platform` (exactly Cmd on Apple platforms, Ctrl elsewhere) or
 *   `cmd` (Cmd, on Apple platforms only).
 * - `shift` and `alt` must match the press exactly, unless `shift` is `'any'` (layouts differ in whether `?` needs Shift)
 *   or `loose` is set (modifiers are ignored altogether).
 * - `key` is compared as typed (letters ignoring case); `code` is the physical key, for keys whose character changes under Shift.
 * - `display` is what the help dialog draws for the key part, when it isn't just `key`.
 */
export interface Combo {
  key: string | readonly string[]
  code?: string
  mod?: 'none' | 'any' | 'platform' | 'cmd'
  shift?: boolean | 'any'
  alt?: boolean
  loose?: boolean
  display?: readonly string[]
}

export interface ShortcutDef {
  id: string
  group: ShortcutGroup
  description: string
  combos: readonly Combo[]
  /** The handler that runs it; `descriptive` rows document keys another file handles. */
  scope: 'file' | 'browser' | 'viewer' | 'search' | 'help' | 'descriptive'
  /** For the scopes above: what the handler returns for this row. */
  action?: string
}

const mod = (m: Combo['mod'] = 'none'): Combo['mod'] => m

export const SHORTCUTS: readonly ShortcutDef[] = [
  // Navigation
  { id: 'open', group: 'navigation', scope: 'descriptive', description: 'Open the selected file or folder', combos: [{ key: 'Enter' }] },
  { id: 'quickLook', group: 'navigation', scope: 'descriptive', description: 'Preview the selected file', combos: [{ key: ' ' }] },
  { id: 'parent', group: 'navigation', scope: 'descriptive', description: 'Go to the parent folder', combos: [{ key: 'Backspace' }] },
  { id: 'goToFolder', group: 'navigation', scope: 'browser', action: 'goToFolder', description: 'Go to folder…', combos: [{ key: 'g', code: 'KeyG', mod: 'platform', shift: true }] },
  {
    id: 'toggleHidden',
    group: 'navigation',
    scope: 'browser',
    action: 'toggleHidden',
    description: 'Show or hide hidden files',
    combos: [{ key: ['.', '>'], code: 'Period', mod: 'platform', shift: true, display: ['.'] }],
  },
  {
    id: 'help',
    group: 'navigation',
    scope: 'help',
    description: 'Show keyboard shortcuts',
    combos: [{ key: '?', shift: 'any' }, { key: '/', mod: 'any', shift: 'any' }],
  },

  // Selection
  {
    id: 'cursor',
    group: 'selection',
    scope: 'descriptive',
    description: 'Move through the files',
    combos: [{ key: 'ArrowDown', display: ['ArrowUp', 'ArrowDown', 'ArrowLeft', 'ArrowRight'] }],
  },
  { id: 'jump', group: 'selection', scope: 'descriptive', description: 'Jump to the first or last file', combos: [{ key: 'Home', display: ['Home', 'End'] }] },
  { id: 'page', group: 'selection', scope: 'descriptive', description: 'Move a page up or down', combos: [{ key: 'PageDown', display: ['PageUp', 'PageDown'] }] },
  { id: 'extend', group: 'selection', scope: 'descriptive', description: 'Extend the selection', combos: [{ key: 'ArrowDown', shift: true, display: ['ArrowUp', 'ArrowDown'] }] },
  { id: 'selectAll', group: 'selection', scope: 'descriptive', description: 'Select everything', combos: [{ key: 'a', mod: 'any' }] },
  { id: 'clear', group: 'selection', scope: 'descriptive', description: 'Clear the selection', combos: [{ key: 'Escape' }] },
  { id: 'typeToSelect', group: 'selection', scope: 'descriptive', description: 'Jump to a name by typing its first letters', combos: [{ key: 'a', display: ['A–Z'] }] },
  {
    id: 'contextMenu',
    group: 'selection',
    scope: 'descriptive',
    description: 'Open the actions menu',
    combos: [{ key: 'ContextMenu', display: ['Menu'] }, { key: 'F10', shift: true }],
  },

  // File actions
  { id: 'rename', group: 'file', scope: 'file', action: 'rename', description: 'Rename', combos: [{ key: 'F2' }] },
  {
    id: 'trash',
    group: 'file',
    scope: 'file',
    action: 'trash',
    description: 'Move to trash',
    combos: [{ key: 'Delete' }, { key: 'Backspace', mod: 'cmd' }],
  },
  { id: 'copy', group: 'file', scope: 'file', action: 'copy', description: 'Copy', combos: [{ key: 'c', mod: 'any' }] },
  { id: 'cut', group: 'file', scope: 'file', action: 'cut', description: 'Cut', combos: [{ key: 'x', mod: 'any' }] },
  { id: 'paste', group: 'file', scope: 'file', action: 'paste', description: 'Paste', combos: [{ key: 'v', mod: 'any' }] },
  { id: 'newFolder', group: 'file', scope: 'file', action: 'newFolder', description: 'New folder', combos: [{ key: 'n', mod: 'any', shift: true }] },
  { id: 'download', group: 'file', scope: 'file', action: 'download', description: 'Download', combos: [{ key: 'Enter', mod: 'any' }] },
  { id: 'star', group: 'file', scope: 'file', action: 'star', description: 'Star or unstar', combos: [{ key: 's' }] },

  // Viewer
  { id: 'viewerClose', group: 'viewer', scope: 'viewer', action: 'close', description: 'Close the viewer', combos: [{ key: 'Escape', loose: true }, { key: ' ' }] },
  { id: 'viewerPrev', group: 'viewer', scope: 'viewer', action: 'prev', description: 'Previous file', combos: [{ key: 'ArrowLeft' }] },
  { id: 'viewerNext', group: 'viewer', scope: 'viewer', action: 'next', description: 'Next file', combos: [{ key: 'ArrowRight' }] },
  { id: 'viewerFind', group: 'viewer', scope: 'descriptive', description: 'Find in a text file or PDF', combos: [{ key: 'f', mod: 'any' }] },
  { id: 'viewerSave', group: 'viewer', scope: 'descriptive', description: 'Save edits to a text file', combos: [{ key: 's', mod: 'any' }] },

  // Search
  { id: 'search', group: 'search', scope: 'search', action: 'search', description: 'Search all files', combos: [{ key: 'k', mod: 'any' }] },
]

function sameKey(typed: string, wanted: string): boolean {
  return typed === wanted || (wanted.length === 1 && typed.toLowerCase() === wanted.toLowerCase())
}

/** Whether the key press is one of `combo`'s ways, on this platform. */
export function matchesCombo(e: KeyLike, combo: Combo, apple: boolean): boolean {
  const m = mod(combo.mod)
  if (m === 'cmd' && !apple) return false
  if (!combo.loose) {
    if (e.altKey !== (combo.alt ?? false)) return false
    if (combo.shift !== 'any' && e.shiftKey !== (combo.shift ?? false)) return false
    if (m === 'none' && (e.ctrlKey || e.metaKey)) return false
    if (m === 'any' && !(e.ctrlKey || e.metaKey)) return false
    if (m === 'platform' && !(apple ? e.metaKey && !e.ctrlKey : e.ctrlKey && !e.metaKey)) return false
    if (m === 'cmd' && !(e.metaKey && !e.ctrlKey)) return false
  }
  const keys = typeof combo.key === 'string' ? [combo.key] : combo.key
  return keys.some((k) => sameKey(e.key, k)) || (combo.code !== undefined && e.code === combo.code)
}

/** The `action` of the first row of `scope` that the key press matches, or null. */
function match(scope: ShortcutDef['scope'], e: KeyLike, apple: boolean): string | null {
  for (const def of SHORTCUTS) {
    if (def.scope === scope && def.combos.some((c) => matchesCombo(e, c, apple))) return def.action ?? def.id
  }
  return null
}

/**
 * What a key press asks for: F2 renames; S stars or unstars; Delete (and Cmd+Backspace on macOS) trashes; Cmd/Ctrl
 * with C, X or V copies, cuts or pastes; Cmd/Ctrl+Enter downloads; Cmd/Ctrl+Shift+N makes a
 * folder. Anything else is null.
 */
export function fileShortcut(e: KeyLike, apple: boolean): FileShortcut | null {
  return match('file', e, apple) as FileShortcut | null
}

/**
 * Cmd+Shift+. (Ctrl+Shift+. elsewhere) shows or hides hidden files, Cmd/Ctrl+Shift+G opens "Go to
 * folder". Shift changes what the period key reports on some layouts ("." becomes ">", and others
 * differ), so the physical key counts too. Cmd on Apple platforms, Ctrl elsewhere; the other one
 * is left alone.
 */
export function browserShortcut(e: KeyLike, apple: boolean): BrowserShortcut | null {
  return match('browser', e, apple) as BrowserShortcut | null
}

/** Escape and Space close the viewer, the arrows step. (Whether the viewer may act on them is for the viewer to say.) */
export function viewerShortcut(e: KeyLike, apple = isApplePlatform()): ViewerShortcut | null {
  return match('viewer', e, apple) as ViewerShortcut | null
}

/** Cmd/Ctrl+K. */
export function searchShortcut(e: KeyLike, apple = isApplePlatform()): boolean {
  return match('search', e, apple) !== null
}

/** `?` or Cmd/Ctrl+/. */
export function helpShortcut(e: KeyLike, apple = isApplePlatform()): boolean {
  return match('help', e, apple) !== null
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

const KEY_NAMES: Record<string, { apple?: string; other?: string }> = {
  ArrowUp: { apple: '↑', other: '↑' },
  ArrowDown: { apple: '↓', other: '↓' },
  ArrowLeft: { apple: '←', other: '←' },
  ArrowRight: { apple: '→', other: '→' },
  Enter: { apple: '↩', other: 'Enter' },
  Backspace: { apple: '⌫', other: 'Backspace' },
  Delete: { apple: 'Delete', other: 'Delete' },
  Escape: { apple: 'esc', other: 'Esc' },
  ' ': { apple: 'Space', other: 'Space' },
  PageUp: { apple: 'Page Up', other: 'Page Up' },
  PageDown: { apple: 'Page Down', other: 'Page Down' },
}

function keyName(key: string, apple: boolean): string {
  const named = KEY_NAMES[key]
  if (named) return (apple ? named.apple : named.other) ?? key
  return key.length === 1 ? key.toUpperCase() : key
}

/**
 * The chips of one combo for this platform: modifiers first (⌘ ⌥ ⇧ on Apple platforms, Ctrl Alt Shift
 * elsewhere), then the key. A combo that only exists on Apple platforms has none elsewhere (null).
 */
export function comboChips(combo: Combo, apple: boolean): string[] | null {
  const m = mod(combo.mod)
  if (m === 'cmd' && !apple) return null
  const chips: string[] = []
  if (m !== 'none') chips.push(apple ? '⌘' : 'Ctrl')
  if (combo.alt) chips.push(apple ? '⌥' : 'Alt')
  if (combo.shift === true) chips.push(apple ? '⇧' : 'Shift')
  const keys = combo.display ?? [typeof combo.key === 'string' ? combo.key : combo.key[0]!]
  for (const k of keys) chips.push(keyName(k, apple))
  return chips
}

/** A row of the help dialog: its description and, per way to press it, the chips. */
export interface ShortcutRow {
  id: string
  description: string
  keys: string[][]
}

/** The table grouped for the help dialog, for this platform. */
export function shortcutSections(apple: boolean): { id: ShortcutGroup; title: string; rows: ShortcutRow[] }[] {
  return SHORTCUT_GROUPS.map((g) => ({
    ...g,
    rows: SHORTCUTS.filter((s) => s.group === g.id).map((s) => ({
      id: s.id,
      description: s.description,
      keys: s.combos.map((c) => comboChips(c, apple)).filter((c): c is string[] => c !== null),
    })),
  }))
}
