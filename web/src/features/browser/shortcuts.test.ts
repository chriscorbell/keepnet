import { describe, expect, it } from 'vitest'
import { browserShortcut, fileShortcut, shortcutLabel } from './shortcuts'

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
