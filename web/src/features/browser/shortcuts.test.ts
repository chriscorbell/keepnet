import { describe, expect, it } from 'vitest'
import { emptySelection, NAV_KEYS, nextIndex, reduceSelection, type NavKey } from './selection'
import {
  browserShortcut,
  comboChips,
  fileShortcut,
  helpShortcut,
  searchShortcut,
  SHORTCUT_GROUPS,
  SHORTCUTS,
  shortcutLabel,
  shortcutSections,
  viewerShortcut,
  type BrowserShortcut,
  type FileShortcut,
} from './shortcuts'
import { isTypeKey } from './typeToSelect'

const k = (key: string, mods: Partial<Record<'ctrlKey' | 'metaKey' | 'altKey' | 'shiftKey', boolean>> = {}) => ({
  key,
  ctrlKey: false,
  metaKey: false,
  altKey: false,
  shiftKey: false,
  ...mods,
})

describe('fileShortcut', () => {
  it('maps F2 and Delete', () => {
    expect(fileShortcut(k('F2'), false)).toBe('rename')
    expect(fileShortcut(k('Delete'), false)).toBe('trash')
    expect(fileShortcut(k('Delete', { shiftKey: true }), false)).toBeNull()
  })

  it('maps Cmd/Ctrl with C, X, V and Shift+N', () => {
    for (const mod of ['ctrlKey', 'metaKey'] as const) {
      expect(fileShortcut(k('c', { [mod]: true }), false)).toBe('copy')
      expect(fileShortcut(k('X', { [mod]: true }), false)).toBe('cut')
      expect(fileShortcut(k('v', { [mod]: true }), false)).toBe('paste')
      expect(fileShortcut(k('N', { [mod]: true, shiftKey: true }), false)).toBe('newFolder')
    }
  })

  it('maps Cmd/Ctrl+Enter to download, and leaves a plain or shifted Enter to the list', () => {
    expect(fileShortcut(k('Enter', { ctrlKey: true }), false)).toBe('download')
    expect(fileShortcut(k('Enter', { metaKey: true }), true)).toBe('download')
    expect(fileShortcut(k('Enter'), false)).toBeNull()
    expect(fileShortcut(k('Enter', { ctrlKey: true, shiftKey: true }), false)).toBeNull()
    expect(fileShortcut(k('Enter', { ctrlKey: true, altKey: true }), false)).toBeNull()
  })

  it('treats Cmd+Backspace as trash on macOS only', () => {
    expect(fileShortcut(k('Backspace', { metaKey: true }), true)).toBe('trash')
    expect(fileShortcut(k('Backspace', { metaKey: true }), false)).toBeNull()
    expect(fileShortcut(k('Backspace'), true)).toBeNull()
  })

  it('leaves everything else alone', () => {
    expect(fileShortcut(k('a', { ctrlKey: true }), false)).toBeNull()
    expect(fileShortcut(k('c', { ctrlKey: true, shiftKey: true }), false)).toBeNull()
    expect(fileShortcut(k('c', { ctrlKey: true, altKey: true }), false)).toBeNull()
    expect(fileShortcut(k('c'), false)).toBeNull()
  })
})

describe('browserShortcut', () => {
  it('toggles hidden files with Cmd+Shift+. on Apple platforms and Ctrl+Shift+. elsewhere', () => {
    expect(browserShortcut(k('.', { metaKey: true, shiftKey: true }), true)).toBe('toggleHidden')
    expect(browserShortcut(k('.', { ctrlKey: true, shiftKey: true }), false)).toBe('toggleHidden')
    // The other modifier is left alone, and so is a press without Shift.
    expect(browserShortcut(k('.', { ctrlKey: true, shiftKey: true }), true)).toBeNull()
    expect(browserShortcut(k('.', { metaKey: true, shiftKey: true }), false)).toBeNull()
    expect(browserShortcut(k('.', { ctrlKey: true }), false)).toBeNull()
    expect(browserShortcut(k('.', { ctrlKey: true, shiftKey: true, altKey: true }), false)).toBeNull()
  })

  it('finds the period key by its physical position when Shift changes what it types', () => {
    expect(browserShortcut({ ...k('>', { ctrlKey: true, shiftKey: true }), code: 'Period' }, false)).toBe('toggleHidden')
    expect(browserShortcut({ ...k('Unidentified', { ctrlKey: true, shiftKey: true }), code: 'Period' }, false)).toBe('toggleHidden')
    expect(browserShortcut({ ...k(',', { ctrlKey: true, shiftKey: true }), code: 'Comma' }, false)).toBeNull()
  })

  it('opens Go to folder with Cmd/Ctrl+Shift+G', () => {
    expect(browserShortcut(k('G', { metaKey: true, shiftKey: true }), true)).toBe('goToFolder')
    expect(browserShortcut(k('g', { ctrlKey: true, shiftKey: true }), false)).toBe('goToFolder')
    expect(browserShortcut(k('g', { ctrlKey: true }), false)).toBeNull()
    expect(browserShortcut(k('n', { ctrlKey: true, shiftKey: true }), false)).toBeNull()
  })

  it('names the shortcuts for menus', () => {
    expect(shortcutLabel('toggleHidden', true)).toBe('⌘⇧.')
    expect(shortcutLabel('toggleHidden', false)).toBe('Ctrl+Shift+.')
    expect(shortcutLabel('goToFolder', false)).toBe('Ctrl+Shift+G')
  })
})

describe('the shortcut table', () => {
  const every = <T extends string>(names: Record<T, true>) => Object.keys(names) as T[]

  it('has a row for every file and folder-view shortcut, and each key maps back to it', () => {
    const files = every<FileShortcut>({ rename: true, trash: true, copy: true, cut: true, paste: true, newFolder: true, download: true, star: true })
    const browser = every<BrowserShortcut>({ toggleHidden: true, goToFolder: true })
    for (const name of files) expect(SHORTCUTS.some((s) => s.scope === 'file' && s.action === name), name).toBe(true)
    for (const name of browser) expect(SHORTCUTS.some((s) => s.scope === 'browser' && s.action === name), name).toBe(true)
    // Every combo of a handled row triggers its own action (on a platform where the combo exists).
    for (const apple of [true, false]) {
      for (const def of SHORTCUTS.filter((s) => s.scope === 'file' || s.scope === 'browser' || s.scope === 'viewer' || s.scope === 'search' || s.scope === 'help')) {
        for (const combo of def.combos) {
          if (combo.mod === 'cmd' && !apple) continue
          const key = typeof combo.key === 'string' ? combo.key : combo.key[0]!
          const press = k(key, {
            ctrlKey: combo.mod === 'any' || (combo.mod === 'platform' && !apple),
            metaKey: combo.mod === 'cmd' || (combo.mod === 'platform' && apple),
            shiftKey: combo.shift === true,
            altKey: combo.alt === true,
          })
          const got =
            def.scope === 'file' ? fileShortcut(press, apple)
            : def.scope === 'browser' ? browserShortcut(press, apple)
            : def.scope === 'viewer' ? viewerShortcut(press, apple)
            : def.scope === 'search' ? (searchShortcut(press, apple) ? 'search' : null)
            : helpShortcut(press, apple) ? 'help' : null
          expect(got, `${def.id} ${key} (apple ${apple})`).toBe(def.action ?? def.id)
        }
      }
    }
  })

  it('lists the groups in the dialog order, each with rows', () => {
    const sections = shortcutSections(false)
    expect(sections.map((s) => s.title)).toEqual(['Navigation', 'Selection', 'File actions', 'Viewer', 'Search'])
    for (const s of sections) expect(s.rows.length, s.title).toBeGreaterThan(0)
    for (const def of SHORTCUTS) expect(SHORTCUT_GROUPS.some((g) => g.id === def.group), def.id).toBe(true)
  })

  it('has unique ids and no row without a key', () => {
    const ids = SHORTCUTS.map((s) => s.id)
    expect(new Set(ids).size).toBe(ids.length)
    for (const s of SHORTCUTS) expect(s.combos.length, s.id).toBeGreaterThan(0)
  })

  it('shows ⌘ ⇧ ⌥ glyphs on Apple platforms and Ctrl Shift Alt elsewhere', () => {
    const chips = (id: string, apple: boolean) => shortcutSections(apple).flatMap((s) => s.rows).find((r) => r.id === id)!.keys
    expect(chips('newFolder', true)).toEqual([['⌘', '⇧', 'N']])
    expect(chips('newFolder', false)).toEqual([['Ctrl', 'Shift', 'N']])
    expect(chips('toggleHidden', true)).toEqual([['⌘', '⇧', '.']])
    expect(chips('download', true)).toEqual([['⌘', '↩']])
    expect(chips('download', false)).toEqual([['Ctrl', 'Enter']])
    expect(chips('help', false)).toEqual([['?'], ['Ctrl', '/']])
    expect(comboChips({ key: 'x', alt: true, mod: 'any' }, true)).toEqual(['⌘', '⌥', 'X'])
    expect(comboChips({ key: 'x', alt: true, mod: 'any' }, false)).toEqual(['Ctrl', 'Alt', 'X'])
  })

  it('lists Cmd+Backspace for trash only on Apple platforms', () => {
    const trash = (apple: boolean) => shortcutSections(apple).flatMap((s) => s.rows).find((r) => r.id === 'trash')!.keys
    expect(trash(true)).toEqual([['Delete'], ['⌘', '⌫']])
    expect(trash(false)).toEqual([['Delete']])
  })

  it('opens help on ? (with or without Shift, as layouts differ) and Cmd/Ctrl+/, and nothing else', () => {
    expect(helpShortcut(k('?', { shiftKey: true }), false)).toBe(true)
    expect(helpShortcut(k('?'), false)).toBe(true)
    expect(helpShortcut(k('/', { ctrlKey: true }), false)).toBe(true)
    expect(helpShortcut(k('/', { metaKey: true }), true)).toBe(true)
    expect(helpShortcut(k('/'), false)).toBe(false)
    expect(helpShortcut(k('?', { ctrlKey: true }), false)).toBe(false)
    expect(helpShortcut(k('?', { altKey: true }), false)).toBe(false)
  })

  it('opens help on Cmd/Ctrl+Shift+/ too, for layouts where / needs Shift (German, Nordic: Ctrl+Shift+7)', () => {
    expect(helpShortcut(k('/', { ctrlKey: true, shiftKey: true }), false)).toBe(true)
    expect(helpShortcut(k('/', { metaKey: true, shiftKey: true }), true)).toBe(true)
    // Alt still disqualifies it, and Shift alone is not enough.
    expect(helpShortcut(k('/', { ctrlKey: true, shiftKey: true, altKey: true }), false)).toBe(false)
    expect(helpShortcut(k('/', { shiftKey: true }), false)).toBe(false)
  })

  it('leaves every other shortcut alone: Shift stays exact where the table says so', () => {
    expect(fileShortcut(k('s', { shiftKey: true }), false)).toBeNull()
    expect(searchShortcut(k('k', { ctrlKey: true, shiftKey: true }), false)).toBe(false)
    expect(browserShortcut(k('g', { ctrlKey: true }), false)).toBeNull()
    expect(helpShortcut(k('k', { ctrlKey: true, shiftKey: true }), false)).toBe(false)
  })

  it('keeps the viewer keys as they were: Escape closes with any modifier, Space and arrows only plain', () => {
    expect(viewerShortcut(k('Escape'), false)).toBe('close')
    expect(viewerShortcut(k('Escape', { shiftKey: true }), false)).toBe('close')
    expect(viewerShortcut(k(' '), false)).toBe('close')
    expect(viewerShortcut(k(' ', { shiftKey: true }), false)).toBeNull()
    expect(viewerShortcut(k('ArrowLeft'), false)).toBe('prev')
    expect(viewerShortcut(k('ArrowRight'), false)).toBe('next')
    expect(viewerShortcut(k('ArrowRight', { ctrlKey: true }), false)).toBeNull()
  })

  it('keeps Cmd/Ctrl+K as search, and only that', () => {
    expect(searchShortcut(k('k', { ctrlKey: true }), false)).toBe(true)
    expect(searchShortcut(k('K', { metaKey: true }), true)).toBe(true)
    expect(searchShortcut(k('k', { ctrlKey: true, shiftKey: true }), false)).toBe(false)
    expect(searchShortcut(k('k'), false)).toBe(false)
  })
})

describe('the rows that describe keys other files handle', () => {
  const descriptive = (id: string) => SHORTCUTS.find((s) => s.id === id && s.scope === 'descriptive')!

  it('names exactly the navigation keys the list moves with', () => {
    const shown = new Set(
      ['cursor', 'jump', 'page', 'extend'].flatMap((id) => descriptive(id).combos.flatMap((c) => c.display ?? [])),
    )
    expect(shown).toEqual(new Set(NAV_KEYS))
  })

  it('shortcuts that move the cursor really do (nextIndex)', () => {
    for (const key of NAV_KEYS) expect(nextIndex(key as NavKey, 2, { count: 10, columns: 3, page: 4 }), key).not.toBeUndefined()
    expect(nextIndex('Home', 5, { count: 10, columns: 1, page: 4 })).toBe(0)
    expect(nextIndex('End', 5, { count: 10, columns: 1, page: 4 })).toBe(9)
  })

  it('Select all and Clear are what the selection reducer does', () => {
    const order = ['/a', '/b', '/c']
    const all = reduceSelection(emptySelection, { type: 'selectAll' }, order)
    expect([...all.selected]).toEqual(order)
    expect(descriptive('selectAll').combos[0]).toMatchObject({ key: 'a', mod: 'any' })
    expect(reduceSelection(all, { type: 'clear' }, order).selected.size).toBe(0)
    expect(descriptive('clear').combos[0]).toMatchObject({ key: 'Escape' })
  })

  it('type to select is plain printable keys, never with Cmd, Ctrl or Alt', () => {
    const plain = { ctrlKey: false, metaKey: false, altKey: false }
    expect(isTypeKey({ key: 'a', ...plain }, null, 0)).toBe(true)
    expect(isTypeKey({ key: 'a', ...plain, ctrlKey: true }, null, 0)).toBe(false)
    expect(isTypeKey({ key: 'Enter', ...plain }, null, 0)).toBe(false)
    expect(descriptive('typeToSelect').combos[0]!.mod).toBeUndefined()
  })
})
